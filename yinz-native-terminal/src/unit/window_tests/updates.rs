use super::*;
use interprocess::os::unix::uds_local_socket::Stream;
use std::fs;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use yinz_ipc::ipc::{IpcReceiverWithContext, IpcSenderWithContext};
use yinz_types::update_client::{
    ClientReply, ClientRequest, ParticipantRequest as Work, Request, SourceArtifact,
};

mod compact_panes;
#[cfg(target_os = "linux")]
mod detached_apps;
#[cfg(target_os = "linux")]
pub(super) mod pane_apps;

type Outcome = Result<ClientReply, String>;

struct Peer {
    rx: IpcReceiverWithContext<ClientToServerMsg>,
    staged: Option<(u64, ReaderSender)>,
}

impl Peer {
    fn receive(&mut self) -> ClientToServerMsg {
        self.rx.recv_client_msg().msg().expect("native IPC reply").0
    }

    fn message(&self, app: &mut App, message: ServerToClientMsg) {
        if let Some((id, tx)) = &self.staged
            && *id != app.connection_id
        {
            tx.send(Ok(message)).unwrap();
            app.receive_switch(*id, Instant::now()).unwrap();
        } else {
            app.handle_message(message, || panic!("unexpected exit"))
                .unwrap();
        }
    }

    fn request(&mut self, app: &mut App, token: &str, request: ClientRequest) -> Outcome {
        self.message(
            app,
            ServerToClientMsg::UpdateRequest(Request {
                token: token.into(),
                request,
            }),
        );
        let ClientToServerMsg::UpdateReply(reply) = self.receive() else {
            panic!("expected UpdateReply")
        };
        assert_eq!(reply.token, token);
        reply.result
    }

    fn complete(&mut self, app: &mut App, job: &str) -> Outcome {
        let mut sequence = 0;
        until("terminal participant result", || {
            sequence += 1;
            let result = self.request(app, &format!("poll-{sequence}"), poll(job));
            (result != Ok(ClientReply::Pending)).then_some(result)
        })
    }

    fn start(&mut self, app: &mut App, token: &str, work: Work) {
        assert_eq!(
            self.request(app, token, ClientRequest::Participant(work)),
            Ok(ClientReply::Pending)
        );
    }

    fn frame(&mut self, app: &mut App) {
        use yinz_types::structured_render::{FrameBuilder, WireCell};
        let mut frame = FrameBuilder::new(18, 2, 10);
        frame.set_full_repaint(true);
        frame.push_row(
            0,
            0,
            &[WireCell {
                ch: 'F' as u32,
                ..WireCell::BLANK
            }],
        );
        self.message(
            app,
            ServerToClientMsg::RenderFrame {
                frame: frame.finish(),
            },
        );
        assert_eq!(app.state.screen().cell(0, 0).character(), 'F');
        assert_eq!(
            self.receive(),
            ClientToServerMsg::RenderFrameAck { seq: 10 }
        );
    }

    fn promote(&mut self, app: &mut App) {
        self.message(app, destination_frame());
        assert_eq!(app.connection_id, self.staged.as_ref().unwrap().0);
        assert!(matches!(
            self.receive(),
            ClientToServerMsg::HostTerminalFocusChanged { .. }
        ));
        assert_eq!(self.receive(), ClientToServerMsg::RenderFrameAck { seq: 9 });
        assert_eq!(
            self.receive(),
            ClientToServerMsg::HostTerminalShown {
                focused: app.focused
            }
        );
    }
}

fn cli_window(
    paths: Arc<yinz_runtime::RuntimePaths>,
    args: TerminalArgs,
    opts: CliArgs,
) -> Result<()> {
    crate::run_graphical_cli_with_updates(paths, args, opts, session_picker::HOOKS)
}

#[test]
fn native_update_route_signal_handler_alone_keeps_updates_disabled() {
    let (mut app, mut peer) = open_local(CliArgs::default(), |paths, args, opts| {
        crate::run_graphical_cli(paths, args, opts, session_picker::HOOKS)
    });
    assert!(app.updates.is_none());
    assert_eq!(
        peer.request(
            &mut app,
            "inventory",
            ClientRequest::Participant(Work::Inventory)
        )
        .unwrap_err(),
        "update participation is disabled for this attachment"
    );
}

fn open_local(
    opts: CliArgs,
    entry: fn(Arc<yinz_runtime::RuntimePaths>, TerminalArgs, CliArgs) -> Result<()>,
) -> (App, Peer) {
    let (_root, paths) = own_paths();
    let host =
        local_entry_test::capture_host(|| entry(paths, TerminalArgs::default(), opts.clone()))
            .unwrap();
    open(switch_app(opts), host, session::Endpoint::Local)
}

fn open(mut app: App, host: Host, endpoint: session::Endpoint) -> (App, Peer) {
    let (local, remote) = UnixStream::pair().unwrap();
    let stream = Stream::from(local).into();
    let mut peer = Peer {
        rx: IpcReceiverWithContext::new(Stream::from(remote).into()),
        staged: None,
    };
    peer.rx
        .set_recv_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    let connection = match endpoint {
        session::Endpoint::Forwarded(label) => {
            let conn = session::forwarded(
                stream,
                label,
                None,
                "forwarded".into(),
                &app.args,
                &Default::default(),
                app.args.opening_size(),
                session::Limits::default(),
                session::Participation::Declined,
            )
            .unwrap();
            assert!(matches!(
                peer.receive(),
                ClientToServerMsg::AttachClient { .. }
            ));
            conn
        },
        session::Endpoint::Local => {
            let sender = IpcSenderWithContext::new(stream);
            session::Connection {
                receiver: sender.get_receiver().unwrap(),
                sender: Arc::new(Mutex::new(sender)),
                endpoint,
                name: "local".into(),
                write_timeout: None,
                indexed: false,
                named_startup: false,
            }
        },
    };
    app.open_connection(Some(connection), host).unwrap();
    (app, peer)
}

fn stage(app: &mut App) -> Peer {
    let (opened, tx) = begin_test_switch(app, Some("peer"), Instant::now());
    let (sender, rx) = switch_peer();
    opened.send(Ok(("peer".into(), sender))).unwrap();
    let pending = app.pending_switch.as_mut().unwrap();
    // This fixture may run hundreds of serialized helpers while holding a staged connection.
    pending.deadline = Instant::now() + Duration::from_secs(50);
    let id = pending.id;
    app.receive_switch(id, Instant::now()).unwrap();
    Peer {
        staged: Some((id, tx)),
        rx,
    }
}

fn cancel(app: &mut App) {
    let escape = keyboard::Press::new(Key::Named(NamedKey::Escape), ModifiersState::empty());
    app.key_pressed(&escape, false).unwrap();
    assert!(app.pending_switch.is_none());
}

// IPC polls and filesystem signals come from a separate executable without an in-process notifier.
fn until<T>(what: &str, mut observe: impl FnMut() -> Option<T>) -> T {
    let end = Instant::now() + Duration::from_secs(30);
    loop {
        if let Some(result) = observe() {
            return result;
        }
        assert!(Instant::now() < end, "timed out waiting for {what}");
        std::thread::park_timeout(Duration::from_millis(2));
    }
}

fn poll(job: &str) -> ClientRequest {
    ClientRequest::Poll { token: job.into() }
}
fn prepare() -> Work {
    Work::Prepare {
        operation: "update".into(),
        release: serde_json::Value::Null,
    }
}
fn rollback() -> Work {
    Work::Rollback {
        operation: "update".into(),
        prepare_unconfirmed: false,
    }
}
fn publish() -> Work {
    Work::Publish {
        operation: "update".into(),
    }
}
fn status() -> Work {
    Work::Status {
        operation: "update".into(),
    }
}
fn value(phase: &str) -> Outcome {
    Ok(ClientReply::Participant(serde_json::json!(phase)))
}

struct Helper(tempfile::TempDir);
impl Helper {
    fn new() -> (Self, App, Peer) {
        let helper = Self(tempfile::tempdir().unwrap());
        let path = helper.path("helper");
        yinz_test_support::write_warm_script(
            &path,
            r#"
cd "$(dirname "$0")" || exit 1
input=$(cat)
case "$input" in
    *'"Prepare"'*) phase=prepare ;;
    *'"Publish"'*) phase=publish ;;
    *'"Rollback"'*) phase=rollback ;;
    *'"Status"'*) phase=status ;;
    *) exit 2 ;;
esac
echo "$phase" >> launches
if [ "$phase" = prepare ]; then
    touch started
    count=0
    while [ -f hold ] && [ ! -f release ]; do
        count=$((count + 1))
        [ "$count" -lt 1000 ] || { echo 'prepare release timed out' >&2; exit 1; }
        sleep 0.02
    done
    touch finished
    if [ -f fail ]; then echo 'fixture prepare diagnostic' >&2; exit 1; fi
fi
printf '{"Ok":"%s"}\n' "$phase"
"#,
        );
        let (mut app, peer) = open_local(CliArgs::default(), cli_window);
        app.updates.as_mut().unwrap().set_test_executable(path);
        (helper, app, peer)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.path().join(name)
    }
    fn signal(&self, name: &str) {
        fs::write(self.path(name), "").unwrap();
    }
    fn wait(&self, name: &str) {
        until(name, || self.path(name).exists().then_some(()));
    }
    fn launches(&self) -> String {
        fs::read_to_string(self.path("launches")).unwrap()
    }
}

impl Drop for Helper {
    fn drop(&mut self) {
        let _ = fs::write(self.path("release"), "");
    }
}

fn restart_ready() -> [ClientRequest; 2] {
    let source_client = yinz_types::data::ClientId::new(1);
    [
        ClientRequest::Restart {
            native: None,
            operation: "update".into(),
            source_client,
            executable: "/unused".into(),
            target: Default::default(),
        },
        ClientRequest::Ready {
            operation: "update".into(),
            source_client,
        },
    ]
}

#[test]
fn native_update_route_startup_failure_releases_pending_participant() {
    let (helper, mut app, mut source) = Helper::new();
    app.show_errors = true;
    app.connection_geometry.received_frame = false;
    helper.signal("hold");
    source.start(&mut app, "job", prepare());
    helper.wait("started");

    app.fail_with(anyhow!("connection failed"), || {
        panic!("error window closed")
    });
    assert!(app.startup_error.is_some());
    assert!(app.updates.is_none());
    assert_eq!(source.receive(), ClientToServerMsg::ClientExited);
    helper.signal("release");
    helper.wait("finished");
}

#[test]
fn native_update_route_verbs_errors_and_connection_tokens() {
    let (helper, mut app, mut source) = Helper::new();
    let key = "a".repeat(256);
    source.start(&mut app, &key, publish());
    assert_eq!(source.complete(&mut app, &key), value("publish"));
    let mut destination = stage(&mut app);
    assert!(destination
        .request(&mut app, "poll-source", poll(&key))
        .unwrap_err()
        .contains("unknown"));
    destination.start(&mut app, &key, rollback());
    assert_eq!(destination.complete(&mut app, &key), value("rollback"));
    assert_eq!(
        source.request(&mut app, &key, ClientRequest::Participant(publish())),
        value("publish")
    );
    cancel(&mut app);
    assert_eq!(
        source.request(&mut app, "after-cancel", poll(&key)),
        value("publish")
    );
    let mut destination = stage(&mut app);
    destination.start(&mut app, &key, prepare());
    destination.promote(&mut app);
    assert_eq!(destination.complete(&mut app, &key), value("prepare"));
    for token in ["", &"b".repeat(257)] {
        assert!(destination
            .request(&mut app, token, poll(&key))
            .unwrap_err()
            .contains("invalid"));
    }
    for request in restart_ready() {
        assert!(destination
            .request(&mut app, "unsupported", request)
            .unwrap_err()
            .contains("restart readiness"));
    }
    destination.frame(&mut app);
    assert_eq!(helper.launches(), "publish\nrollback\nprepare\n");
}

#[test]
fn native_update_route_forwarded_and_embedded_windows_decline_before_dispatch() {
    for endpoint in [
        session::Endpoint::Forwarded(Some("label".into())),
        session::Endpoint::Forwarded(None),
        session::Endpoint::Local,
    ] {
        let local = matches!(endpoint, session::Endpoint::Local);
        let before = Updates::test_counts();
        let (mut app, mut peer) = match endpoint {
            session::Endpoint::Local => open_local(CliArgs::default(), crate::run),
            session::Endpoint::Forwarded(Some(_)) => {
                open(switch_app(CliArgs::default()), Host::YinzCli, endpoint)
            },
            session::Endpoint::Forwarded(None) => {
                open(switch_app(CliArgs::default()), Host::Embedding, endpoint)
            },
        };
        app.connection_geometry.received_frame = false;
        let disabled = |outcome: Outcome| {
            assert_eq!(
                outcome.unwrap_err(),
                "update participation is disabled for this attachment"
            )
        };
        for established in [false, true] {
            if established {
                app.handshake = session::Handshake::Selected(Default::default(), None);
                peer.frame(&mut app);
            }
            let chunk = Work::SourceChunk {
                operation: "op".into(),
                artifact: SourceArtifact {
                    target: "target".into(),
                    sha256: "a".into(),
                    binary_sha256: "b".into(),
                    size: 1,
                },
                offset: 0,
                bytes: vec![0],
            };
            for work in [
                Work::Inventory,
                chunk,
                prepare(),
                publish(),
                rollback(),
                status(),
                Work::Commit {
                    operation: "op".into(),
                },
            ] {
                disabled(peer.request(&mut app, "disabled", ClientRequest::Participant(work)));
            }
            for request in restart_ready().into_iter().chain([poll("unknown")]) {
                disabled(peer.request(&mut app, "envelope", request));
            }
        }
        if local {
            let mut destination = stage(&mut app);
            disabled(destination.request(
                &mut app,
                "staged",
                ClientRequest::Participant(prepare()),
            ));
            destination.promote(&mut app);
            disabled(destination.request(
                &mut app,
                "active",
                ClientRequest::Participant(prepare()),
            ));
            destination.frame(&mut app);
        }
        assert!(app.updates.is_none());
        assert_eq!(Updates::test_counts(), before);
    }
}

/// Release updates (#258) reach only the CLI window's own interactive opening: recording,
/// timed, headless and embedded openings decline, and only a local CLI opening installs the
/// participant `Updates`. Forwarded windows are covered by the tests above.
#[test]
fn local_participation_is_only_the_interactive_cli_window() {
    let participation = |host: Host, args: TerminalArgs| {
        let mut app = switch_app(CliArgs::default());
        app.args = args;
        app.local_participation(host)
    };
    assert_eq!(
        participation(Host::YinzCli, TerminalArgs::default()),
        session::Participation::Participant
    );
    for (what, args) in [
        (
            "--record",
            TerminalArgs {
                record: Some("recording.cast".into()),
                ..Default::default()
            },
        ),
        (
            "--duration-secs",
            TerminalArgs {
                duration_secs: Some(1),
                ..Default::default()
            },
        ),
        (
            "--headless",
            TerminalArgs {
                headless: true,
                ..Default::default()
            },
        ),
    ] {
        assert_eq!(
            participation(Host::YinzCli, args),
            session::Participation::Declined,
            "{what}"
        );
    }
    assert_eq!(
        participation(Host::Embedding, TerminalArgs::default()),
        session::Participation::Declined,
        "an embedded window"
    );
    for (what, host, endpoint, participates) in [
        ("local CLI", Host::YinzCli, session::Endpoint::Local, true),
        (
            "local embedded",
            Host::Embedding,
            session::Endpoint::Local,
            false,
        ),
        (
            "forwarded CLI",
            Host::YinzCli,
            session::Endpoint::Forwarded(Some("label".into())),
            false,
        ),
        (
            "forwarded embedded",
            Host::Embedding,
            session::Endpoint::Forwarded(None),
            false,
        ),
    ] {
        let (app, _peer) = open(switch_app(CliArgs::default()), host, endpoint);
        assert_eq!(app.updates.is_some(), participates, "{what}");
        assert_eq!(
            matches!(app.handshake, session::Handshake::CaptureOpening { .. }),
            participates,
            "{what}"
        );
    }
}

fn pressure(failure: bool) {
    let (helper, mut app, mut source) = Helper::new();
    for i in 0..62 {
        let key = i.to_string();
        source.start(&mut app, &key, status());
        assert_eq!(source.complete(&mut app, &key), value("status"));
    }
    if failure {
        helper.signal("fail");
    }
    source.start(&mut app, "held", prepare());
    helper.wait("finished");
    let mut peer = stage(&mut app);
    for i in 0..67 {
        let token = format!("peer-{i}");
        assert_eq!(
            admit_after_settlement(&mut app, &mut peer, &token),
            Ok(ClientReply::Pending)
        );
        assert_eq!(peer.complete(&mut app, &token), value("status"));
        if i == 1 {
            let result = if failure {
                source.request(&mut app, "held", ClientRequest::Participant(prepare()))
            } else {
                source.request(&mut app, "delayed-poll", poll("held"))
            };
            let expected = if failure {
                Err("participant helper failed: fixture prepare diagnostic".into())
            } else {
                value("prepare")
            };
            assert_eq!(result, expected);
            assert!(source
                .request(&mut app, "held", ClientRequest::Participant(rollback()))
                .unwrap_err()
                .contains("different request"));
        }
    }
    let replay = source.request(&mut app, "held", ClientRequest::Participant(prepare()));
    if failure {
        assert_eq!(
            replay.unwrap_err(),
            "participant helper failed: fixture prepare diagnostic"
        );
    } else {
        assert_eq!(replay, value("prepare"));
    }
    assert_eq!(
        helper
            .launches()
            .lines()
            .filter(|s| *s == "prepare")
            .count(),
        1
    );
    assert_eq!(helper.launches().lines().count(), 130);
}

// Distinct requests collect each preceding worker without delivering its result to its owner.
fn admit_after_settlement(app: &mut App, peer: &mut Peer, token: &str) -> Outcome {
    until("previous worker to settle", || {
        let result = peer.request(app, token, ClientRequest::Participant(status()));
        match result {
            Err(error) if error.contains("still running") => None,
            result => Some(result),
        }
    })
}

#[test]
fn native_update_route_switch_reclaims_only_the_departed_owners_capacity() {
    let (_helper, mut app, mut source) = Helper::new();
    // A bookmarked source stays connected and keeps its update slots.
    let (_root, paths) = own_paths();
    app.paths = paths;
    for i in 0..63 {
        assert_eq!(
            admit_after_settlement(&mut app, &mut source, &format!("source-{i}")),
            Ok(ClientReply::Pending)
        );
    }

    // Each staged owner takes the only free slot. Keep the source results unobserved
    // across attempts so each discarded destination must release its own slot.
    let mut fill_last_slot = |app: &mut App| {
        let mut dest = stage(app);
        assert_eq!(
            admit_after_settlement(app, &mut dest, "destination"),
            Ok(ClientReply::Pending)
        );
        assert!(admit_after_settlement(app, &mut source, "overflow")
            .unwrap_err()
            .contains("too many"));
        dest
    };

    let _cancelled = fill_last_slot(&mut app);
    cancel(&mut app);
    let _timed_out = fill_last_slot(&mut app);
    let pending = app.pending_switch.as_ref().unwrap();
    app.receive_switch(pending.id, pending.deadline).unwrap();
    assert!(app.pending_switch.is_none());

    let mut failed = fill_last_slot(&mut app);
    let (id, events) = failed.staged.take().unwrap();
    drop(failed);
    events.send(Ok(destination_frame())).unwrap();
    app.receive_switch(id, Instant::now()).unwrap();
    assert!(app.pending_switch.is_none());
    assert_eq!(app.connection_id, 0);

    let mut dest = fill_last_slot(&mut app);
    dest.promote(&mut app);
    assert!(app.parked.is_empty());
    // Admission precedes delivery of the destination result. Only releasing
    // the departed source can make room, and the destination must still replay.
    dest.start(&mut app, "after-promotion", status());
    assert_eq!(dest.complete(&mut app, "destination"), value("status"));
    assert_eq!(dest.complete(&mut app, "after-promotion"), value("status"));
}

#[test]
fn native_update_route_delayed_poll_survives_peer_cache_pressure() {
    pressure(false);
}
#[test]
fn native_update_route_failed_prepare_retransmission_survives_peer_cache_pressure() {
    pressure(true);
}

#[test]
fn native_update_progress_prepare_keeps_frames_and_polls_responsive() {
    let (helper, mut app, mut peer) = Helper::new();
    helper.signal("hold");
    peer.start(&mut app, "prepare", prepare());
    helper.wait("started");
    assert_eq!(
        peer.request(&mut app, "while-held", poll("prepare")),
        Ok(ClientReply::Pending)
    );
    assert_eq!(
        peer.request(&mut app, "prepare", ClientRequest::Participant(prepare())),
        Ok(ClientReply::Pending)
    );
    peer.frame(&mut app);
    assert!(!helper.path("finished").exists());
    helper.signal("release");
    assert_eq!(peer.complete(&mut app, "prepare"), value("prepare"));
    assert_eq!(helper.launches(), "prepare\n");
}

fn assert_busy(app: &mut App, peer: &mut Peer) {
    assert!(peer
        .request(app, "rollback", ClientRequest::Participant(rollback()))
        .unwrap_err()
        .contains("still running"));
}

fn finish_rollback(helper: &Helper, app: &mut App, peer: &mut Peer) {
    assert_eq!(helper.launches(), "prepare\n");
    helper.signal("release");
    helper.wait("finished");
    until("rollback after abandoned prepare", || {
        let result = peer.request(app, "rollback", ClientRequest::Participant(rollback()));
        if let Err(error) = result {
            assert!(error.contains("still running"), "{error}");
            return None;
        }
        assert_eq!(result, Ok(ClientReply::Pending));
        Some(())
    });
    assert_eq!(peer.complete(app, "rollback"), value("rollback"));
    assert_eq!(helper.launches(), "prepare\nrollback\n");
}

#[test]
fn native_update_progress_promoted_peer_waits_for_retired_source() {
    let (helper, mut app, mut source) = Helper::new();
    helper.signal("hold");
    source.start(&mut app, "prepare", prepare());
    helper.wait("started");
    let mut dest = stage(&mut app);
    assert_busy(&mut app, &mut dest);
    dest.promote(&mut app);
    assert_busy(&mut app, &mut dest);
    finish_rollback(&helper, &mut app, &mut dest);
}

#[test]
fn native_update_progress_source_waits_for_cancelled_or_failed_destination() {
    for failed in [false, true] {
        let (helper, mut app, mut source) = Helper::new();
        let mut dest = stage(&mut app);
        helper.signal("hold");
        dest.start(&mut app, "prepare", prepare());
        helper.wait("started");
        if failed {
            // The destination can send its repaint and disappear before accepting report_ready.
            let (id, events) = dest.staged.take().unwrap();
            drop(dest);
            events.send(Ok(destination_frame())).unwrap();
            app.receive_switch(id, Instant::now()).unwrap();
            assert!(app
                .switch_notice
                .as_deref()
                .unwrap()
                .contains("confirm destination"));
        } else {
            cancel(&mut app);
        }
        assert_eq!(app.connection_id, 0);
        assert_busy(&mut app, &mut source);
        finish_rollback(&helper, &mut app, &mut source);
    }
}

#[test]
fn native_update_progress_unread_active_reply_has_a_bounded_write() {
    use std::io::{ErrorKind, Write};
    let mut app = switch_app(Default::default());
    app.endpoint = session::Endpoint::Forwarded(Some("host".into()));
    app.recovery = Some(Recovery::new(
        "host".into(),
        Replacements::default().reattach(),
    ));
    assert!(app.recoverable());
    let (mut raw, remote) = UnixStream::pair().unwrap();
    let sender = IpcSenderWithContext::new(Stream::from(raw.try_clone().unwrap()).into());
    app.sender = Some(AttachedSender::new(Arc::new(Mutex::new(sender))));
    let mut peer = Peer {
        rx: IpcReceiverWithContext::new(Stream::from(remote.try_clone().unwrap()).into()),
        staged: None,
    };
    peer.rx
        .set_recv_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    for write_timeout in [Some(yinz_client::remote_recovery::WRITE_TIMEOUT), None] {
        app.write_timeout = write_timeout;
        raw.set_write_timeout(write_timeout).unwrap();
        assert_eq!(
            peer.request(&mut app, "first", poll("missing")),
            Err("update participation is disabled for this attachment".into())
        );
        assert_eq!(raw.write_timeout().unwrap(), write_timeout);
    }
    raw.set_nonblocking(true).unwrap();
    for block in [&[0u8; 8192][..], &[0][..]] {
        loop {
            match raw.write(block) {
                Ok(n) => assert_ne!(n, 0),
                Err(error) if error.kind() == ErrorKind::WouldBlock => break,
                Err(error) => panic!("fill send buffer: {error}"),
            }
        }
    }
    raw.set_nonblocking(false).unwrap();
    let (done, completed) = mpsc::channel();
    std::thread::scope(|scope| {
        scope.spawn(move || {
            if completed.recv_timeout(Duration::from_secs(8)).is_err() {
                remote.shutdown(std::net::Shutdown::Both).unwrap();
            }
        });
        let started = Instant::now();
        let error = app
            .handle_message(
                ServerToClientMsg::UpdateRequest(Request {
                    token: "blocked".into(),
                    request: poll("missing"),
                }),
                || panic!(),
            )
            .unwrap_err();
        assert!(
            error.to_string().contains("send native update reply"),
            "{error:#}"
        );
        assert!(started.elapsed() < Duration::from_secs(5));
        done.send(()).unwrap();
        app.fail_with(error, || panic!("a lost forward should reconnect"));
        assert!(app.recovering());
    });
}

#[test]
fn native_update_inventory_reports_running_image_and_selected_installation() {
    // Set home paths before any project-directory lazy statics can be initialized.
    const ROOT: &str = "YINZ_NATIVE_UPDATE_INVENTORY_ROOT";
    let Some(root) = std::env::var_os(ROOT).map(PathBuf::from) else {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                std::thread::current().name().unwrap(),
                "--nocapture",
            ])
            .env(ROOT, &root)
            .env("HOME", &root)
            .env("XDG_DATA_HOME", root.join("data"))
            .env("XDG_CONFIG_HOME", root.join("config"))
            .env("XDG_CACHE_HOME", root.join("cache"))
            .env("XDG_STATE_HOME", root.join("state"))
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert!(String::from_utf8_lossy(&result.stdout).contains("1 passed"));
        return;
    };
    let mut inputs = yinz_runtime::PathInputs::from_process().unwrap();
    let default_dir = inputs.project_data_dir.clone();
    assert!(default_dir.starts_with(&root));
    // Open a window while only the system installation exists. A fresh helper
    // will prefer the user directory once it appears.
    inputs.system_data_dir = root.join("system");
    fs::create_dir_all(&inputs.system_data_dir).unwrap();
    let mut app = switch_app(CliArgs::default());
    app.paths = Arc::new(yinz_runtime::RuntimePaths::resolve(&inputs).unwrap());
    assert_eq!(app.paths.data_dir(), inputs.system_data_dir);
    let default_window = open(app, Host::YinzCli, session::Endpoint::Local);
    fs::create_dir_all(&default_dir).unwrap();
    assert_eq!(crate::testing::paths().data_dir(), default_dir);
    let selected = root.join("explicit");
    assert_ne!(selected, default_dir);
    let executable = Path::new(
        &std::env::var_os("YINZ_TEST_WORKER_BINARY")
            .expect("cargo x test provides the worktree helper"),
    )
    .canonicalize()
    .unwrap();
    assert_ne!(
        executable,
        std::env::current_exe().unwrap().canonicalize().unwrap()
    );
    let opts = CliArgs {
        data_dir: Some(selected.clone()),
        ..Default::default()
    };
    let explicit_window = open_local(opts, cli_window);
    for ((app, peer), expected_dir) in [
        (default_window, inputs.system_data_dir),
        (explicit_window, selected),
    ] {
        check_inventory(app, peer, &executable, &expected_dir);
        assert_eq!(fs::read_dir(&default_dir).unwrap().count(), 0);
    }
}

fn check_inventory(mut app: App, mut peer: Peer, executable: &Path, selected: &Path) {
    app.updates
        .as_mut()
        .unwrap()
        .set_test_executable(executable.to_owned());
    peer.start(&mut app, "identity", Work::Inventory);
    let result = peer.complete(&mut app, "identity");
    use yinz_types::session_update::{Capabilities, Installation, CAPABILITIES_ARG};
    let target = match (std::env::consts::OS, std::env::consts::ARCH) {
        ("linux", "x86_64") => "x86_64-unknown-linux-gnu",
        ("linux", "aarch64") => "aarch64-unknown-linux-gnu",
        ("macos", "aarch64") => "aarch64-apple-darwin",
        (os, arch) => {
            assert!(result
                .unwrap_err()
                .contains(&format!("no Yinz release available for {os}/{arch}")));
            return;
        },
    };
    let ClientReply::Participant(value) = result.unwrap() else {
        panic!("expected inventory")
    };
    let inventory: Installation = serde_json::from_value(value).unwrap();
    assert_eq!(
        inventory.host,
        fs::read_to_string(selected.join(".update-host-id")).unwrap()
    );
    assert_eq!(inventory.data_dir, selected.canonicalize().unwrap());
    assert_eq!(inventory.executable, executable);
    assert_eq!(inventory.target, target);
    assert_eq!(inventory.running_version, yinz_runtime::consts::VERSION);
    let output = std::process::Command::new(executable)
        .arg(CAPABILITIES_ARG)
        .output()
        .unwrap();
    assert!(output.status.success());
    let installed: Capabilities = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(inventory.installed_version, installed.build_version);
    if cfg!(target_os = "linux") {
        let running = yinz_runtime::session_update::running_executable_digest().unwrap();
        assert_eq!(
            inventory.capabilities.source_binary_sha256.as_ref(),
            Some(&running)
        );
        assert_ne!(installed.source_binary_sha256.unwrap(), running);
    } else {
        assert_eq!(inventory.capabilities.source_binary_sha256, None);
    }
}

fn negotiate_capture(app: &mut App, peer: &mut Peer) -> yinz_types::render_negotiation::Agreement {
    use yinz_types::render_negotiation as caps;
    peer.message(app, advertisement(Some(caps::REVISION)));
    let ClientToServerMsg::NativeRenderRequest(caps::Request::Offer(offer)) = peer.receive() else {
        panic!("expected a native render offer");
    };
    let agreement = offer.select(None).unwrap();
    peer.message(
        app,
        ServerToClientMsg::NativeRenderResult(caps::Decision::Selected(agreement.clone())),
    );
    agreement
}

fn supervised_frame(agreement: yinz_types::render_negotiation::Agreement) -> Vec<u8> {
    use yinz_terminal::output::{NativePaneScroll, NativeRenderState, Output};
    use yinz_types::{
        data::{ClientId, PaneId},
        internal_ids::TerminalId,
        structured_render::{GeometryRecord, PaneRect, PANE_SELECTABLE},
    };
    let client = ClientId::new(1);
    let mut output = Output::default();
    output.add_clients(&[client].into_iter().collect(), Default::default(), None);
    output.set_native_geometry(
        client,
        GeometryRecord {
            panes: vec![PaneRect {
                rows: 2,
                cols: 18,
                flags: PANE_SELECTABLE,
                ..Default::default()
            }],
        },
        vec![NativePaneScroll {
            header_rows: 0,
            pane: PaneId::Terminal(TerminalId::new(4)),
            supervisor: Some(*b"012345abcdef"),
            state: None,
        }],
    );
    let mut frames = output.serialize_native(
        &mut std::collections::HashMap::from([(
            client,
            NativeRenderState::negotiated(agreement, None, None),
        )]),
        &std::collections::HashMap::from([(client, Size { rows: 2, cols: 18 })]),
        &Default::default(),
    );
    frames.remove(&client).unwrap()
}

#[test]
fn native_capture_recordings_keep_previous_frame_vocabulary() {
    use yinz_types::structured_render::decode;
    let directory = tempfile::tempdir().unwrap();
    for (headless, recorded, duration) in [
        (true, true, None),
        (false, true, None),
        (false, false, Some(5)),
        (false, false, None),
    ] {
        let mut app = switch_app(CliArgs::default());
        let path = directory
            .path()
            .join(if headless { "headless" } else { "window" });
        app.args.record = recorded.then(|| path.clone());
        app.args.headless = headless;
        app.args.duration_secs = duration;
        app.recorder = Recorder::new(app.args.record.as_deref());
        let frame = if headless {
            let (local, remote) = UnixStream::pair().unwrap();
            let sender = IpcSenderWithContext::new(Stream::from(local).into());
            let connection = session::Connection {
                receiver: sender.get_receiver().unwrap(),
                sender: Arc::new(Mutex::new(sender)),
                name: "fixture".into(),
                endpoint: session::Endpoint::Local,
                write_timeout: None,
                indexed: false,
                named_startup: false,
            };
            std::thread::scope(|scope| {
                let args = app.args.clone();
                let capture = scope.spawn(move || session::headless(connection, &args));
                let mut server =
                    IpcSenderWithContext::<ServerToClientMsg>::new(Stream::from(remote).into());
                let mut rx = server.get_receiver::<ClientToServerMsg>().unwrap();
                rx.set_recv_timeout(Some(Duration::from_secs(10))).unwrap();
                server
                    .send_server_msg(advertisement(Some(
                        yinz_types::render_negotiation::REVISION,
                    )))
                    .unwrap();
                let ClientToServerMsg::NativeRenderRequest(
                    yinz_types::render_negotiation::Request::Offer(offer),
                ) = rx.recv_client_msg().msg().unwrap().0
                else {
                    panic!("expected headless offer")
                };
                let agreement = offer.select(None).unwrap();
                server
                    .send_server_msg(ServerToClientMsg::NativeRenderResult(
                        yinz_types::render_negotiation::Decision::Selected(agreement.clone()),
                    ))
                    .unwrap();
                let frame = supervised_frame(agreement);
                server
                    .send_server_msg(ServerToClientMsg::RenderFrame {
                        frame: frame.clone(),
                    })
                    .unwrap();
                assert!(matches!(
                    rx.recv_client_msg().msg().unwrap().0,
                    ClientToServerMsg::RenderFrameAck { .. }
                ));
                server
                    .send_server_msg(ServerToClientMsg::Exit {
                        exit_reason: ExitReason::Normal,
                    })
                    .unwrap();
                capture.join().unwrap().unwrap();
                frame
            })
        } else {
            let (mut app, mut peer) = open(app, Host::YinzCli, session::Endpoint::Local);
            let agreement = negotiate_capture(&mut app, &mut peer);
            let frame = supervised_frame(agreement);
            app.connection_geometry.received_frame = false;
            peer.message(
                &mut app,
                ServerToClientMsg::RenderFrame {
                    frame: frame.clone(),
                },
            );
            assert!(matches!(
                peer.receive(),
                ClientToServerMsg::RenderFrameAck { .. }
            ));
            frame
        };
        if recorded {
            let saved = fs::read(path).unwrap();
            assert_eq!(
                u32::from_le_bytes(saved[..4].try_into().unwrap()) as usize,
                frame.len()
            );
            assert_eq!(&saved[4..], frame);
            assert!(decode(&saved[4..]).unwrap().pane_associations().is_empty());
        } else if duration.is_some() {
            assert!(decode(&frame).unwrap().pane_associations().is_empty());
        } else {
            assert_eq!(decode(&frame).unwrap().pane_associations().len(), 1);
        }
    }
}

pub(super) fn left_button(app: &mut App, state: ElementState) {
    mouse_button(app, MouseButton::Left, state);
}

fn mouse_button(app: &mut App, button: MouseButton, state: ElementState) {
    app.event(
        WindowEvent::MouseInput {
            device_id: winit::event::DeviceId::dummy(),
            state,
            button,
        },
        || panic!("unexpected exit during drag"),
    )
    .unwrap();
}

pub(super) fn wheel(app: &mut App, delta: MouseScrollDelta) {
    app.event(
        WindowEvent::MouseWheel {
            device_id: winit::event::DeviceId::dummy(),
            delta,
            phase: winit::event::TouchPhase::Moved,
        },
        || panic!("unexpected exit during scroll"),
    )
    .unwrap();
}

pub(super) fn point_at(app: &mut App, row: usize, column: usize) {
    let metrics = app.cache.metrics();
    point_at_pixel(
        app,
        (column as f64 + 0.5) * f64::from(metrics.width),
        (row as f64 + 0.5) * f64::from(metrics.height),
    );
}

/// Moves the pointer to `(dx, dy)` pixels from the grid's top-left corner.
fn point_at_pixel(app: &mut App, dx: f64, dy: f64) {
    let (x, y) = app.content_origin((0, 0));
    app.event(
        WindowEvent::CursorMoved {
            device_id: winit::event::DeviceId::dummy(),
            position: winit::dpi::PhysicalPosition::new(f64::from(x) + dx, f64::from(y) + dy),
        },
        || panic!("unexpected exit during motion"),
    )
    .unwrap();
}

const MOUSE_SENTINEL: &str = "mouse-sentinel";

/// Drains the session mouse events sent so far. A poll for an unknown update token always
/// replies and leaves the pointer state alone. A focus change would not: a repeated focus value
/// sends nothing, and a focus change resets the last reported motion.
fn sent_mouse(app: &mut App, peer: &mut Peer) -> Vec<MouseEvent> {
    peer.message(
        app,
        ServerToClientMsg::UpdateRequest(Request {
            token: MOUSE_SENTINEL.into(),
            request: poll("no-such-update-job"),
        }),
    );
    let mut events = Vec::new();
    loop {
        match peer.receive() {
            ClientToServerMsg::Mouse { event, .. }
            | ClientToServerMsg::Action {
                action: Action::MouseEvent { event },
                ..
            } => events.push(event),
            ClientToServerMsg::UpdateReply(reply) if reply.token == MOUSE_SENTINEL => {
                return events;
            },
            other => panic!("expected a session mouse event, got {other:?}"),
        }
    }
}

fn kinds(events: &[MouseEvent]) -> Vec<MouseEventType> {
    events.iter().map(|event| event.event_type).collect()
}

/// The cells of `events`, which must all be motions.
fn motion_cells(events: &[MouseEvent]) -> Vec<Position> {
    events
        .iter()
        .map(|event| {
            assert_eq!(event.event_type, MouseEventType::Motion);
            event.position
        })
        .collect()
}

fn at(row: i32, column: u16) -> Position {
    Position::new(row, column)
}

/// Moves across `cells` cells of `row` one pixel at a time, starting `start` pixels into the
/// row, and returns the number of pointer events.
fn sweep(app: &mut App, row: usize, start: f64, cells: usize) -> usize {
    let metrics = app.cache.metrics();
    let (width, height) = (f64::from(metrics.width), f64::from(metrics.height));
    let mut moves = 0;
    let mut x = start;
    while x < start + cells as f64 * width {
        point_at_pixel(app, x, (row as f64 + 0.5) * height);
        moves += 1;
        x += 1.0;
    }
    moves
}

// Before #467 every pointer event was one session write: with 8x20 px cells, 8 sub-cell moves
// sent 8 motions, a one-pixel sweep across 3 cells sent 24, and 8 moves over the padding sent 8.
#[test]
fn sub_cell_and_padding_motion_reports_each_cell_once() {
    let (mut app, mut peer) = open_local(CliArgs::default(), cli_window);
    let metrics = app.cache.metrics();
    let (width, height) = (f64::from(metrics.width), f64::from(metrics.height));
    assert!(width >= 8.0, "cells need room for sub-cell moves");
    for step in 0..8 {
        point_at_pixel(
            &mut app,
            2.0 * width + f64::from(step) * (width - 1.0) / 8.0,
            1.5 * height,
        );
    }
    assert_eq!(motion_cells(&sent_mouse(&mut app, &mut peer)), [at(1, 2)]);

    let moves = sweep(&mut app, 1, 0.25, 3);
    assert!(moves >= 3 * 8);
    assert_eq!(
        motion_cells(&sent_mouse(&mut app, &mut peer)),
        [at(1, 0), at(1, 1), at(1, 2)]
    );
    point_at(&mut app, 1, 3);
    point_at(&mut app, 1, 3);
    assert_eq!(motion_cells(&sent_mouse(&mut app, &mut peer)), [at(1, 3)]);

    // Padding and positions past the grid clamp to the edge cell, which is reported once.
    for step in 0..8 {
        point_at_pixel(&mut app, -1.0 - f64::from(step), -1.0 - f64::from(step));
    }
    let size = app.state.size();
    for step in 0..8 {
        point_at_pixel(
            &mut app,
            (size.cols as f64 + 1.0) * width + f64::from(step),
            1.5 * height,
        );
    }
    assert_eq!(
        motion_cells(&sent_mouse(&mut app, &mut peer)),
        [at(0, 0), at(1, size.cols as u16 - 1)]
    );

    // A modifier change makes the same cell's motion a different report.
    app.modifiers = ModifiersState::ALT;
    point_at_pixel(&mut app, (size.cols as f64 + 2.0) * width, 1.5 * height);
    point_at_pixel(&mut app, (size.cols as f64 + 3.0) * width, 1.5 * height);
    let events = sent_mouse(&mut app, &mut peer);
    assert_eq!(motion_cells(&events), [at(1, size.cols as u16 - 1)]);
    assert!(events[0].alt);
}

#[test]
fn held_drag_and_click_report_each_cell_once() {
    let (mut app, mut peer) = open_local(CliArgs::default(), cli_window);
    let width = f64::from(app.cache.metrics().width);
    point_at_pixel(&mut app, 0.25, 30.0);
    assert_eq!(motion_cells(&sent_mouse(&mut app, &mut peer)), [at(1, 0)]);

    // A press holds its cell: same-cell motion with the button held adds nothing.
    left_button(&mut app, ElementState::Pressed);
    for x in [1.25, 2.25, width - 1.0] {
        point_at_pixel(&mut app, x, 30.0);
    }
    let events = sent_mouse(&mut app, &mut peer);
    assert_eq!(kinds(&events), [MouseEventType::Press]);
    assert_eq!(events[0].position, at(1, 0));
    assert!(events[0].left);

    let moves = sweep(&mut app, 1, width, 2);
    assert!(moves >= 2 * 8);
    left_button(&mut app, ElementState::Released);
    let events = sent_mouse(&mut app, &mut peer);
    assert_eq!(
        kinds(&events),
        [
            MouseEventType::Motion,
            MouseEventType::Motion,
            MouseEventType::Release
        ]
    );
    assert_eq!(events[0].position, at(1, 1));
    assert_eq!(events[1].position, at(1, 2));
    assert!(events.iter().all(|event| event.left));

    // The server clears hover on a press, so the first motion after a click is sent even in
    // the same cell; later ones are not.
    left_button(&mut app, ElementState::Pressed);
    left_button(&mut app, ElementState::Released);
    for step in 0..4 {
        point_at_pixel(&mut app, 3.0 * width - 1.0 - f64::from(step), 30.0);
    }
    let events = sent_mouse(&mut app, &mut peer);
    assert_eq!(
        kinds(&events),
        [
            MouseEventType::Press,
            MouseEventType::Release,
            MouseEventType::Motion
        ]
    );
    assert_eq!(events[2].position, at(1, 2));
    assert!(!events[2].left && !events[2].right && !events[2].middle);
}

#[test]
fn mouse_mode_wheel_focus_and_pointer_crossings_reset_motion() {
    let (mut app, mut peer) = open_local(CliArgs::default(), cli_window);
    point_at(&mut app, 0, 1);
    point_at(&mut app, 0, 1);
    assert_eq!(motion_cells(&sent_mouse(&mut app, &mut peer)), [at(0, 1)]);

    peer.message(&mut app, ServerToClientMsg::SetMouseMode { enabled: false });
    point_at(&mut app, 0, 1);
    peer.message(&mut app, ServerToClientMsg::SetMouseMode { enabled: true });
    point_at(&mut app, 0, 1);
    point_at(&mut app, 0, 1);
    assert_eq!(motion_cells(&sent_mouse(&mut app, &mut peer)), [at(0, 1)]);

    // Every wheel step is sent, and the next same-cell motion is too.
    for _ in 0..2 {
        wheel(&mut app, MouseScrollDelta::LineDelta(0.0, 2.0));
    }
    point_at(&mut app, 0, 1);
    point_at(&mut app, 0, 1);
    let events = sent_mouse(&mut app, &mut peer);
    assert_eq!(
        kinds(&events),
        [
            MouseEventType::Press,
            MouseEventType::Press,
            MouseEventType::Press,
            MouseEventType::Press,
            MouseEventType::Motion
        ]
    );
    assert!(events[..4].iter().all(|event| event.wheel_up));

    for focused in [false, true] {
        app.event(WindowEvent::Focused(focused), || panic!())
            .unwrap();
        assert_eq!(
            peer.receive(),
            ClientToServerMsg::HostTerminalFocusChanged { focused }
        );
        point_at(&mut app, 0, 1);
        point_at(&mut app, 0, 1);
        assert_eq!(motion_cells(&sent_mouse(&mut app, &mut peer)), [at(0, 1)]);
    }

    let device_id = winit::event::DeviceId::dummy();
    for crossing in [
        WindowEvent::CursorLeft { device_id },
        WindowEvent::CursorEntered { device_id },
    ] {
        app.event(crossing, || panic!()).unwrap();
        point_at(&mut app, 0, 1);
        point_at(&mut app, 0, 1);
        assert_eq!(motion_cells(&sent_mouse(&mut app, &mut peer)), [at(0, 1)]);
    }
}

// What the pointer was on would stay hovered, like the tooltip of the icon in the tab bar's corner.
// A server from before the message closes the connection at one it does not know.
#[test]
fn a_pointer_that_leaves_the_window_ends_its_hover_if_the_session_can() {
    use yinz_types::render_negotiation as caps;
    let device_id = winit::event::DeviceId::dummy();
    for agreed in [true, false] {
        let (mut app, mut peer) = open_local(CliArgs::default(), cli_window);
        let mut offer = caps::Offer::reader(None);
        if !agreed {
            offer.features &= !caps::POINTER_LEAVE;
        }
        app.state.negotiate(offer.select(None).unwrap(), None);
        point_at(&mut app, 0, 0);
        assert_eq!(motion_cells(&sent_mouse(&mut app, &mut peer)), [at(0, 0)]);
        app.event(WindowEvent::CursorLeft { device_id }, || panic!())
            .unwrap();
        if agreed {
            assert_eq!(peer.receive(), ClientToServerMsg::PointerLeft);
        }
        // Nothing else follows, and coming back says nothing by itself.
        app.event(WindowEvent::CursorEntered { device_id }, || panic!())
            .unwrap();
        assert!(sent_mouse(&mut app, &mut peer).is_empty());
    }
}

// The server scrolls a drag selection one step per held-button motion beyond the pane and has
// no timer of its own, so motion past the grid keeps reporting its clamped edge cell.
#[test]
fn held_motion_past_the_grid_reports_every_move() {
    let (mut app, mut peer) = open_local(CliArgs::default(), cli_window);
    let metrics = app.cache.metrics();
    let (width, height) = (f64::from(metrics.width), f64::from(metrics.height));
    let size = app.state.size();
    let (last_row, last_col) = (size.rows as i32 - 1, size.cols as u16 - 1);
    let below = size.rows as f64 * height;
    point_at_pixel(&mut app, 0.5 * width, 1.5 * height);
    assert_eq!(motion_cells(&sent_mouse(&mut app, &mut peer)), [at(1, 0)]);

    left_button(&mut app, ElementState::Pressed);
    for step in 0..4 {
        point_at_pixel(&mut app, 0.5 * width, -1.0 - 3.0 * f64::from(step));
    }
    // Back over the edge cell, the same report is a repeat again.
    point_at_pixel(&mut app, 0.25 * width, 0.25 * height);
    point_at_pixel(&mut app, 0.5 * width, 0.5 * height);
    for step in 0..4 {
        point_at_pixel(&mut app, 0.5 * width, below + 1.0 + f64::from(step));
    }
    left_button(&mut app, ElementState::Released);
    let events = sent_mouse(&mut app, &mut peer);
    assert_eq!(events.len(), 10, "{events:?}");
    assert_eq!(events[0].event_type, MouseEventType::Press);
    assert_eq!(motion_cells(&events[1..5]), [at(0, 0); 4]);
    assert_eq!(motion_cells(&events[5..9]), [at(last_row, 0); 4]);
    assert_eq!(events[9].event_type, MouseEventType::Release);
    assert!(events.iter().all(|event| event.left));

    // Buttonless motion past the grid is hover, reported once per clamped cell.
    for step in 0..4 {
        point_at_pixel(&mut app, 0.5 * width, below + 1.0 + f64::from(step));
    }
    assert_eq!(
        motion_cells(&sent_mouse(&mut app, &mut peer)),
        [at(last_row, 0)]
    );

    // Any held button counts, and so do positions past a side edge.
    let right = |app: &mut App, state| {
        app.event(
            WindowEvent::MouseInput {
                device_id: winit::event::DeviceId::dummy(),
                state,
                button: MouseButton::Right,
            },
            || panic!("unexpected exit during drag"),
        )
        .unwrap();
    };
    right(&mut app, ElementState::Pressed);
    for step in 0..3 {
        point_at_pixel(
            &mut app,
            (size.cols as f64 + 1.0) * width + f64::from(step),
            0.5 * height,
        );
    }
    right(&mut app, ElementState::Released);
    let events = sent_mouse(&mut app, &mut peer);
    assert_eq!(events.len(), 5, "{events:?}");
    assert_eq!(motion_cells(&events[1..4]), [at(0, last_col); 3]);
    assert!(events[1..4].iter().all(|event| event.right && !event.left));
}

/// Reports a motion in `cell` (arriving from the next column), then checks that after `reset`
/// the next two motions in the same cell send exactly one report. They go to the peer `reset`
/// returns, if any, else to `peer`.
fn assert_resets_motion(
    app: &mut App,
    peer: &mut Peer,
    cell: (usize, usize),
    reset: impl FnOnce(&mut App, &mut Peer) -> Option<Peer>,
) -> Option<Peer> {
    let expected = at(cell.0 as i32, cell.1 as u16);
    point_at(app, cell.0, cell.1 + 1);
    point_at(app, cell.0, cell.1);
    point_at(app, cell.0, cell.1);
    assert_eq!(
        motion_cells(&sent_mouse(app, peer)),
        [at(cell.0 as i32, cell.1 as u16 + 1), expected]
    );
    let mut replaced = reset(app, peer);
    point_at(app, cell.0, cell.1);
    point_at(app, cell.0, cell.1);
    let after = replaced.as_mut().unwrap_or(peer);
    assert_eq!(motion_cells(&sent_mouse(app, after)), [expected]);
    replaced
}

#[test]
fn attachment_adoption_and_unready_pane_reset_motion() {
    let (mut app, mut peer) = open_local(CliArgs::default(), cli_window);
    // Until adoption the old attachment stays active and takes the motion, so only adoption
    // tells the next same-cell motion to reach the new session.
    let mut destination = assert_resets_motion(&mut app, &mut peer, (1, 2), |app, source| {
        let mut destination = stage(app);
        point_at(app, 1, 2);
        assert_eq!(motion_cells(&sent_mouse(app, source)), []);
        destination.promote(app);
        Some(destination)
    })
    .unwrap();

    // A pane that is not ready drops motion, and the first motion once it is ready is sent.
    assert_resets_motion(&mut app, &mut destination, (1, 2), |app, peer| {
        app.connection_geometry.received_frame = false;
        point_at(app, 1, 2);
        peer.frame(app);
        None
    });
}

#[test]
fn local_link_and_selection_gestures_reset_motion() {
    const URI: &str = "https://example.org/link";
    let (mut app, mut peer) = open_local(CliArgs::default(), cli_window);
    crate::testing::painter::Painter::apply(&mut app.state, |p| {
        p.links(&[(1, URI)]);
        p.linked(0, 0, "link", 1);
    });
    links::launch::forget_opened();
    assert_resets_motion(&mut app, &mut peer, (0, 1), |app, _| {
        app.modifiers = ModifiersState::CONTROL;
        left_button(app, ElementState::Pressed);
        left_button(app, ElementState::Released);
        app.modifiers = ModifiersState::empty();
        None
    });
    assert_eq!(links::launch::opened()[0].1, URI);

    assert_resets_motion(&mut app, &mut peer, (0, 1), |app, _| {
        app.modifiers = ModifiersState::SHIFT;
        left_button(app, ElementState::Pressed);
        assert!(app.selection.dragging());
        left_button(app, ElementState::Released);
        app.modifiers = ModifiersState::empty();
        None
    });
}

#[test]
fn local_link_and_canceled_drag_consume_motion_and_release() {
    const URI: &str = "https://example.org/link";
    let (mut app, mut peer) = open_local(CliArgs::default(), cli_window);
    crate::testing::painter::Painter::apply(&mut app.state, |p| {
        p.links(&[(1, URI)]);
        p.linked(0, 0, "link", 1);
    });
    peer.message(&mut app, ServerToClientMsg::SetMouseMode { enabled: false });
    point_at(&mut app, 0, 0);
    peer.message(&mut app, ServerToClientMsg::SetMouseMode { enabled: true });
    links::launch::forget_opened();
    app.modifiers = ModifiersState::CONTROL | ModifiersState::SHIFT;
    left_button(&mut app, ElementState::Pressed);
    assert_eq!(links::launch::opened()[0].1, URI);
    point_at(&mut app, 0, 1);
    left_button(&mut app, ElementState::Released);

    app.modifiers = ModifiersState::SHIFT;
    left_button(&mut app, ElementState::Pressed);
    assert!(app.selection.dragging());
    app.event(WindowEvent::Focused(false), || panic!()).unwrap();
    assert!(!app.selection.dragging());
    assert_eq!(
        peer.receive(),
        ClientToServerMsg::HostTerminalFocusChanged { focused: false }
    );
    app.modifiers = ModifiersState::empty();
    point_at(&mut app, 0, 2);
    left_button(&mut app, ElementState::Released);

    // The next ordinary session gesture is the first mouse input on the wire.
    left_button(&mut app, ElementState::Pressed);
    point_at(&mut app, 0, 3);
    left_button(&mut app, ElementState::Released);
    for kind in [
        MouseEventType::Press,
        MouseEventType::Motion,
        MouseEventType::Release,
    ] {
        let (ClientToServerMsg::Mouse { event, .. }
        | ClientToServerMsg::Action {
            action: Action::MouseEvent { event },
            ..
        }) = peer.receive()
        else {
            panic!("expected a session mouse event");
        };
        assert_eq!(event.event_type, kind);
        assert!(event.left);
    }
}

fn capture_identity(
    operation: uuid::Uuid,
    original: yinz_types::data::ClientId,
    connection: u64,
) -> capture::CaptureIdentity {
    capture::CaptureIdentity {
        connection,
        operation,
        original,
        target: None,
        grant: Some(yinz_types::update_client::NativeGrant {
            revision: yinz_types::update_client::NATIVE_RESUME_REVISION,
            operation: operation.to_string(),
            source_client: original,
            claim: yinz_types::update_client::NativeClaim {
                attempt: uuid::Uuid::new_v4(),
                generation: 1,
                destination: yinz_types::session_update::ServerIdentity {
                    server_pid: 1,
                    server_instance: "capture-test-destination".into(),
                },
            },
        }),
    }
}

fn capture_private(
    app: &mut App,
    id: &capture::CaptureIdentity,
    bounds: &resume::Bounds,
    maximized: bool,
    fullscreen: bool,
) -> serde_json::Value {
    app.begin_capture_observed(id.clone(), bounds.clone(), maximized, fullscreen)
        .unwrap();
    let record = until("private capture", || {
        app.poll_capture(Instant::now()).unwrap()
    });
    let mut value = None;
    yinz_client::update::resume::dispatch_resume(app.paths.clone(), &record.path(), |_, claim| {
        value = Some(serde_json::to_value(resume::NativeResume::decode(&claim)?).unwrap());
        Ok(0)
    })
    .unwrap();
    value.unwrap()
}

#[test]
fn native_capture_private_selection_survives_mouse_mode_and_pane_focus_changes() {
    use yinz_types::{
        data::ClientId,
        internal_ids::TerminalId,
        structured_render::{
            FrameBuilder, GeometryRecord, PaneAssociation, PaneRect, ScrollEntry, ScrollRecord,
            WireCell, ATTR_GROUP_CONTINUE, PANE_FOCUSED, PANE_SELECTABLE, PANE_WANTS_MOUSE,
        },
    };
    let directory = tempfile::tempdir().unwrap();
    let (mut app, mut peer) = open_local(CliArgs::default(), cli_window);
    app.paths = Arc::new(
        yinz_runtime::RuntimePaths::resolve(&yinz_runtime::paths::PathInputs::for_root(
            directory.path(),
        ))
        .unwrap(),
    );
    negotiate_capture(&mut app, &mut peer);
    app.connection_geometry.received_frame = false;
    let pane = PaneRect {
        cols: 9,
        rows: 2,
        flags: PANE_SELECTABLE,
        ..Default::default()
    };
    let geometry = |first_flags, second_flags| GeometryRecord {
        panes: vec![
            PaneRect {
                flags: pane.flags | first_flags,
                ..pane
            },
            PaneRect {
                x: 9,
                flags: pane.flags | second_flags,
                ..pane
            },
        ],
    };
    let associations = [
        PaneAssociation {
            pane: 0,
            terminal: TerminalId::new(4),
            supervisor: *b"012345abcdef",
        },
        PaneAssociation {
            pane: 1,
            terminal: TerminalId::new(5),
            supervisor: *b"abcdef012345",
        },
    ];
    let mut frame = FrameBuilder::new(18, 2, 1);
    frame.set_full_repaint(true);
    frame.push_geometry(&geometry(PANE_FOCUSED, 0));
    frame.push_pane_associations(&associations);
    let cell = |ch, width, attrs| WireCell {
        ch,
        width,
        attrs,
        ..WireCell::BLANK
    };
    let joined = frame.cluster("👩‍").unwrap();
    frame.push_row(
        0,
        0,
        &[
            cell('a' as u32, 1, 0),
            cell('漢' as u32, 2, 0),
            WireCell::BLANK,
            cell('b' as u32, 1, 0),
            cell(joined, 2, 0),
            WireCell::BLANK,
            cell('👧' as u32, 2, ATTR_GROUP_CONTINUE),
            WireCell::BLANK,
        ],
    );
    peer.message(
        &mut app,
        ServerToClientMsg::RenderFrame {
            frame: frame.finish(),
        },
    );
    assert_eq!(peer.receive(), ClientToServerMsg::RenderFrameAck { seq: 1 });
    let id = capture_identity(uuid::Uuid::new_v4(), ClientId::new(7), app.connection_id);
    let bounds = resume::Bounds {
        inner: [800, 600],
        outer: None,
        monitor: None,
        scale: 1.0,
    };
    peer.message(&mut app, ServerToClientMsg::SetMouseMode { enabled: true });
    app.modifiers = ModifiersState::SHIFT;
    for (anchor, head, units) in [
        (2, 3, &["漢", "b"][..]),
        (3, 2, &["漢", "b"][..]),
        (2, 5, &["漢", "b", "👩‍👧"][..]),
        (6, 2, &["漢", "b", "👩‍👧"][..]),
        (5, 6, &["👩‍👧"][..]),
        (6, 5, &["👩‍👧"][..]),
    ] {
        point_at(&mut app, 0, anchor);
        assert!(
            matches!(peer.receive(), ClientToServerMsg::Mouse { event, .. } if event.event_type == MouseEventType::Motion)
        );
        left_button(&mut app, ElementState::Pressed);
        point_at(&mut app, 0, head);
        left_button(&mut app, ElementState::Released);
        assert_eq!(
            app.selection.text(app.state.screen()).unwrap(),
            units.concat()
        );
        let record = capture_private(&mut app, &id, &bounds, false, false);
        let selection = &record["selection"];
        assert_eq!(selection["source"]["terminal"], 4);
        assert_eq!(selection["reverse"], anchor > head);
        assert_eq!(selection["selected"], units.len());
        let first = selection["before"].as_u64().unwrap() as usize;
        assert_eq!(
            &selection["pattern"].as_array().unwrap()[first..first + units.len()],
            units
        );
    }

    {
        let mut clipboard = app.clipboard.lock().unwrap();
        clipboard.set("regular");
        clipboard.set_primary("primary");
    }
    let mut before = capture_private(&mut app, &id, &bounds, false, false);
    let repaint = |app: &mut App, peer: &mut Peer, seq, first_flags, second_flags, scroll| {
        let mut update = FrameBuilder::new(18, 2, seq);
        update.push_geometry(&geometry(first_flags, second_flags));
        update.push_pane_associations(&associations);
        if let Some(entry) = scroll {
            update.push_scroll(&ScrollRecord {
                entries: vec![entry],
            });
        }
        peer.message(
            app,
            ServerToClientMsg::RenderFrame {
                frame: update.finish(),
            },
        );
        assert_eq!(peer.receive(), ClientToServerMsg::RenderFrameAck { seq });
        capture_private(app, &id, &bounds, false, false)
    };
    assert_eq!(
        repaint(&mut app, &mut peer, 2, PANE_FOCUSED, PANE_WANTS_MOUSE, None),
        before
    );

    // A plain click is forwarded to the second pane. Only focus moves in the
    // resulting frame, so the private record still identifies the first pane.
    app.modifiers = ModifiersState::empty();
    point_at(&mut app, 0, 11);
    left_button(&mut app, ElementState::Pressed);
    left_button(&mut app, ElementState::Released);
    for kind in [
        MouseEventType::Motion,
        MouseEventType::Press,
        MouseEventType::Release,
    ] {
        let (ClientToServerMsg::Mouse { event, .. }
        | ClientToServerMsg::Action {
            action: Action::MouseEvent { event },
            ..
        }) = peer.receive()
        else {
            panic!("expected mouse input in the second pane");
        };
        assert_eq!(event.position, Position::new(0, 11));
        assert_eq!(event.event_type, kind);
        assert!(!event.shift);
        assert_eq!(event.left, kind != MouseEventType::Motion);
    }
    let focused = PANE_FOCUSED | PANE_WANTS_MOUSE;
    assert_eq!(repaint(&mut app, &mut peer, 3, 0, focused, None), before);

    // Each pane scrolls down by its full height. Both pages display identical cells,
    // so the scroll entry alone distinguishes the old occurrence from the new one.
    let page_down = |pane| Some(ScrollEntry { pane, lines: -2 });
    assert_eq!(
        repaint(&mut app, &mut peer, 4, 0, focused, page_down(1)),
        before
    );
    assert!(before
        .as_object_mut()
        .unwrap()
        .remove("selection")
        .is_some());
    assert_eq!(
        repaint(&mut app, &mut peer, 5, 0, focused, page_down(0)),
        before
    );
    assert_eq!(
        app.selection.text(app.state.screen()).as_deref(),
        Some("👩‍👧")
    );
}

#[test]
fn native_capture_private_round_trip_after_reload_and_attachment_change() {
    use crate::resume::Bounds;
    use yinz_types::{
        data::ClientId,
        internal_ids::TerminalId,
        structured_render::{
            FrameBuilder, GeometryRecord, PaneAssociation, PaneRect, WireCell, PANE_SELECTABLE,
        },
    };
    let directory = tempfile::tempdir().unwrap();
    let config = directory.path().join("config.kdl");
    fs::write(
        &config,
        "theme \"dracula\"\nterminal { system_fonts false; font_size 12; }",
    )
    .unwrap();
    let (mut app, mut source) = open_local(
        CliArgs {
            config: Some(config),
            ..Default::default()
        },
        cli_window,
    );
    app.paths = Arc::new(
        yinz_runtime::RuntimePaths::resolve(&yinz_runtime::paths::PathInputs::for_root(
            directory.path(),
        ))
        .unwrap(),
    );
    negotiate_capture(&mut app, &mut source);
    app.connection_geometry.received_frame = false;
    let mut frame = FrameBuilder::new(18, 2, 1);
    frame.set_full_repaint(true);
    frame.push_geometry(&GeometryRecord {
        panes: vec![PaneRect {
            cols: 18,
            rows: 2,
            flags: PANE_SELECTABLE,
            ..Default::default()
        }],
    });
    frame.push_pane_associations(&[PaneAssociation {
        pane: 0,
        terminal: TerminalId::new(4),
        supervisor: *b"012345abcdef",
    }]);
    frame.push_row(
        0,
        0,
        &"hello"
            .chars()
            .map(|ch| WireCell {
                ch: ch as u32,
                ..WireCell::BLANK
            })
            .collect::<Vec<_>>(),
    );
    source.message(
        &mut app,
        ServerToClientMsg::RenderFrame {
            frame: frame.finish(),
        },
    );
    assert_eq!(
        source.receive(),
        ClientToServerMsg::RenderFrameAck { seq: 1 }
    );
    source.message(&mut app, ServerToClientMsg::ConfigFileUpdated);
    app.change_scale(1.5, 1.25).unwrap();
    app.mouse_mode = false;
    point_at(&mut app, 0, 0);
    left_button(&mut app, ElementState::Pressed);
    point_at(&mut app, 0, 3);
    left_button(&mut app, ElementState::Released);
    {
        let mut clipboard = app.clipboard.lock().unwrap();
        clipboard.set("regular 🦀");
        clipboard.set_primary("primary α");
    }
    let id = capture_identity(uuid::Uuid::new_v4(), ClientId::new(7), app.connection_id);
    let normal = Bounds {
        inner: [8192, 4320],
        outer: None,
        monitor: None,
        scale: 1.25,
    };
    let current: Bounds = serde_json::from_value(serde_json::json!({"inner":[9000,4500],"outer":[3,5],"monitor":{"name":"display","origin":[0,0],"size":[9000,4500]},"scale":1.25})).unwrap();
    let first = capture_private(&mut app, &id, &normal, false, false);
    assert!(first["window"]["normal"].is_null());
    assert!(first["window"]["current"]["monitor"].is_null());
    app.event(WindowEvent::Focused(false), || panic!()).unwrap();
    assert_eq!(
        source.receive(),
        ClientToServerMsg::HostTerminalFocusChanged { focused: false }
    );
    app.event(
        WindowEvent::Resized(PhysicalSize::new(8192, 4320)),
        || panic!(),
    )
    .unwrap();
    assert!(std::mem::take(&mut app.configure_pending));
    resume::sample_normal(
        &mut app.normal_bounds,
        Some(normal.clone()),
        true,
        None,
        app.focused,
    );
    assert!(app.normal_bounds.is_none());
    app.event(WindowEvent::Focused(true), || panic!()).unwrap();
    assert_eq!(
        source.receive(),
        ClientToServerMsg::HostTerminalFocusChanged { focused: true }
    );
    assert!(std::mem::take(&mut app.configure_pending));
    resume::sample_normal(
        &mut app.normal_bounds,
        Some(normal.clone()),
        true,
        None,
        app.focused,
    );
    let saved = capture_private(&mut app, &id, &current, true, false);
    assert_eq!(saved["target"]["name"], "local");
    assert_eq!(saved["operation"], id.operation.to_string());
    assert_eq!(saved["source_client"], 7);
    assert_eq!(saved["settings"]["font_size"], 12.0);
    assert_eq!(saved["fonts"]["size"], 30.0);
    assert_eq!(saved["fonts"]["system_fonts"], false);
    assert_eq!(saved["paints"], serde_json::to_value(app.paints).unwrap());
    assert_eq!(saved["zoom"], 1.5);
    assert_eq!(saved["scale"], 1.25);
    assert_eq!(
        saved["window"]["normal"],
        serde_json::to_value(&normal).unwrap()
    );
    assert_eq!(
        saved["window"]["current"],
        serde_json::to_value(&current).unwrap()
    );
    assert_eq!(saved["window"]["fullscreen"], false);
    assert_eq!(saved["window"]["maximized"], true);
    assert_eq!(saved["clipboard"]["regular"]["text"], "regular 🦀");
    assert_eq!(saved["clipboard"]["primary"]["text"], "primary α");
    assert_eq!(saved["selection"]["selected"], 4);
    assert_eq!(saved["selection"]["source"]["terminal"], 4);
    assert_eq!(
        saved["paints"]["foreground"],
        serde_json::json!([248, 248, 242])
    );
    let pane = PaneRect {
        cols: 18,
        rows: 2,
        flags: PANE_SELECTABLE,
        ..Default::default()
    };
    let replace_supervisor = |supervisor, seq| {
        let mut change = FrameBuilder::new(18, 2, seq);
        change.push_geometry(&GeometryRecord { panes: vec![pane] });
        change.push_pane_associations(&[PaneAssociation {
            pane: 0,
            terminal: TerminalId::new(4),
            supervisor,
        }]);
        change.finish()
    };
    source.message(
        &mut app,
        ServerToClientMsg::RenderFrame {
            frame: replace_supervisor(*b"abcdef012345", 2),
        },
    );
    assert_eq!(
        source.receive(),
        ClientToServerMsg::RenderFrameAck { seq: 2 }
    );
    app.mouse_mode = true;
    left_button(&mut app, ElementState::Pressed);
    assert!(matches!(source.receive(), ClientToServerMsg::Mouse { .. }));
    app.mouse_mode = false;
    left_button(&mut app, ElementState::Released);
    assert!(capture_private(&mut app, &id, &current, true, false)
        .get("selection")
        .is_none());

    // The press belongs to the old supervisor even if the pane is replaced at
    // identical coordinates and the session starts mouse reporting before release.
    point_at(&mut app, 0, 0);
    left_button(&mut app, ElementState::Pressed);
    point_at(&mut app, 0, 3);
    source.message(
        &mut app,
        ServerToClientMsg::RenderFrame {
            frame: replace_supervisor(*b"012345abcdef", 3),
        },
    );
    assert_eq!(
        source.receive(),
        ClientToServerMsg::RenderFrameAck { seq: 3 }
    );
    source.message(&mut app, ServerToClientMsg::SetMouseMode { enabled: true });
    left_button(&mut app, ElementState::Released);
    let changed_during_drag = capture_private(&mut app, &id, &current, true, false);
    assert!(changed_during_drag.get("selection").is_none());
    assert_eq!(changed_during_drag["window"], saved["window"]);
    assert_eq!(changed_during_drag["clipboard"], saved["clipboard"]);
    assert_eq!(
        app.selection.text(app.state.screen()).as_deref(),
        Some("hell")
    );
    source.message(&mut app, ServerToClientMsg::SetMouseMode { enabled: false });

    point_at(&mut app, 0, 0);
    left_button(&mut app, ElementState::Pressed);
    point_at(&mut app, 0, 3);
    left_button(&mut app, ElementState::Released);
    assert!(app.selection.source_selection(&app.state).is_some());
    let mut duplicate = FrameBuilder::new(18, 2, 4);
    duplicate.push_geometry(&GeometryRecord { panes: vec![pane] });
    duplicate.push_pane_associations(&[PaneAssociation {
        pane: 0,
        terminal: TerminalId::new(4),
        supervisor: *b"012345abcdef",
    }]);
    duplicate.push_row(
        1,
        0,
        &"hello"
            .chars()
            .map(|ch| WireCell {
                ch: ch as u32,
                ..WireCell::BLANK
            })
            .collect::<Vec<_>>(),
    );
    source.message(
        &mut app,
        ServerToClientMsg::RenderFrame {
            frame: duplicate.finish(),
        },
    );
    assert_eq!(
        source.receive(),
        ClientToServerMsg::RenderFrameAck { seq: 4 }
    );
    let ambiguous = capture_private(&mut app, &id, &current, true, false);
    assert!(ambiguous.get("selection").is_none());
    assert_eq!(ambiguous["clipboard"], saved["clipboard"]);
    let mut unmapped = FrameBuilder::new(18, 2, 5);
    unmapped.set_full_repaint(true);
    source.message(
        &mut app,
        ServerToClientMsg::RenderFrame {
            frame: unmapped.finish(),
        },
    );
    assert_eq!(
        source.receive(),
        ClientToServerMsg::RenderFrameAck { seq: 5 }
    );
    let stale = capture_private(&mut app, &id, &current, true, false);
    assert!(stale.get("selection").is_none());
    assert_eq!(stale["window"], saved["window"]);
    assert_eq!(stale["clipboard"], saved["clipboard"]);
    let mut large = FrameBuilder::new(2050, 1, 6);
    large.set_full_repaint(true);
    large.push_geometry(&GeometryRecord {
        panes: vec![PaneRect {
            cols: 2050,
            rows: 1,
            flags: PANE_SELECTABLE,
            ..Default::default()
        }],
    });
    large.push_pane_associations(&[PaneAssociation {
        pane: 0,
        terminal: TerminalId::new(4),
        supervisor: *b"012345abcdef",
    }]);
    source.message(
        &mut app,
        ServerToClientMsg::RenderFrame {
            frame: large.finish(),
        },
    );
    assert_eq!(
        source.receive(),
        ClientToServerMsg::RenderFrameAck { seq: 6 }
    );
    app.selection.start(&app.state, 0, 0);
    app.selection.extend(0, 2048);
    app.selection.finalize_selection(&app.state);
    let oversized = capture_private(&mut app, &id, &current, true, false);
    assert!(oversized.get("selection").is_none());
    assert_eq!(oversized["window"], saved["window"]);
    assert_eq!(oversized["clipboard"], saved["clipboard"]);
    // A pinned terminal above a selection-capable tiled plugin. With the floating
    // layer hidden, the underlying plugin has neither an association nor an
    // under-floating flag. Its wider rectangle also contains the drag.
    let mut pinned = FrameBuilder::new(18, 2, 7);
    pinned.set_full_repaint(true);
    pinned.push_geometry(&GeometryRecord {
        panes: vec![
            pane,
            PaneRect {
                x: 4,
                cols: 7,
                rows: 1,
                left: 1,
                right: 1,
                flags: PANE_SELECTABLE | yinz_types::structured_render::PANE_FLOATING,
                ..Default::default()
            },
        ],
    });
    pinned.push_pane_associations(&[PaneAssociation {
        pane: 1,
        terminal: TerminalId::new(5),
        supervisor: *b"abcdef012345",
    }]);
    pinned.push_row(
        0,
        0,
        &"tile|float|plugin"
            .chars()
            .map(|ch| WireCell {
                ch: ch as u32,
                ..WireCell::BLANK
            })
            .collect::<Vec<_>>(),
    );
    source.message(
        &mut app,
        ServerToClientMsg::RenderFrame {
            frame: pinned.finish(),
        },
    );
    assert_eq!(
        source.receive(),
        ClientToServerMsg::RenderFrameAck { seq: 7 }
    );
    app.modifiers = ModifiersState::SHIFT;
    point_at(&mut app, 0, 5);
    left_button(&mut app, ElementState::Pressed);
    point_at(&mut app, 0, 7);
    left_button(&mut app, ElementState::Released);
    assert_eq!(
        app.selection.text(app.state.screen()).as_deref(),
        Some("flo")
    );
    let pinned = capture_private(&mut app, &id, &current, true, false);
    assert!(pinned.get("selection").is_none());
    assert_eq!(pinned["clipboard"], saved["clipboard"]);
    assert_eq!(pinned["window"], saved["window"]);
    let rename = |name: &str| ServerToClientMsg::RenamedSession { name: name.into() };
    let renamed = "active\tsource";
    for fail in [false, true] {
        let pending = stage(&mut app);
        let staged = pending.staged.as_ref().unwrap().0;
        pending.message(&mut app, rename("discarded"));
        source.message(&mut app, rename(renamed));
        assert!(app
            .begin_capture_observed(id.clone(), normal.clone(), false, false)
            .is_err());
        if fail {
            pending.message(
                &mut app,
                ServerToClientMsg::RenderFrame {
                    frame: FrameBuilder::new(18, 2, 3).finish(),
                },
            );
        } else {
            cancel(&mut app);
        }
        app.receive_switch(staged, Instant::now()).unwrap();
        assert_eq!(app.connection_id, id.connection);
        let saved = capture_private(&mut app, &id, &current, true, false);
        assert_eq!(saved["target"]["name"], renamed);
        assert_eq!(saved["source_client"], 7);
    }
    app.begin_capture_observed(id.clone(), current.clone(), true, true)
        .unwrap();
    let mut pending = stage(&mut app);
    pending.message(&mut app, rename("B"));
    pending.message(&mut app, rename("C"));
    assert_eq!(app.args.session_name.as_deref(), Some(renamed));
    assert!(app.poll_capture(Instant::now()).is_err());
    pending.promote(&mut app);
    assert!(app
        .begin_capture_observed(id.clone(), normal.clone(), false, false)
        .is_err());
    let promoted = capture_identity(uuid::Uuid::new_v4(), ClientId::new(19), app.connection_id);
    until("retired clipboard reader released", || {
        (app.capture_workers.alive() == 0).then_some(())
    });
    let saved = capture_private(&mut app, &promoted, &current, false, true);
    assert_eq!(saved["window"]["maximized"], false);
    assert_eq!(saved["window"]["fullscreen"], true);
    assert_eq!(
        saved["target"],
        serde_json::to_value(SessionConnection {
            name: Some("C".into()),
            ..Default::default()
        })
        .unwrap()
    );
    assert_eq!(saved["source_client"], 19);
    assert_eq!(saved["operation"], promoted.operation.to_string());
    assert!(saved.get("selection").is_none());
    assert_eq!(saved["clipboard"]["primary"]["text"], "primary α");
    pending.frame(&mut app);
}

#[test]
fn native_capture_stalled_reader_setup_has_bounded_handback() {
    use crate::input::clipboard::{ClipboardRead, REAP_MARGIN};
    use crate::resume::{ClipboardState, ClipboardText, NativeResume};
    let (mut app, _peer) = open_local(Default::default(), cli_window);
    let fixture: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../src/unit/fixtures/client-resume-native-v3.json"
    ))
    .unwrap();
    let state_for = |target: &str, operation: uuid::Uuid| {
        let mut state: NativeResume = serde_json::from_value(fixture["state"].clone()).unwrap();
        state.target = SessionConnection {
            name: Some(target.into()),
            ..Default::default()
        };
        state.operation = operation;
        if let Some(grant) = &mut state.grant {
            grant.operation = operation.to_string();
        }
        state
    };
    let state = state_for("local", uuid::Uuid::new_v4());
    let id = capture_identity(state.operation, state.source_client, app.connection_id);
    let current = state.window.current.clone();
    let (release, wait) = std::sync::mpsc::channel();
    let (started, observe) = std::sync::mpsc::channel();
    app.start_clipboard_capture(
        id.connection,
        "local".into(),
        state,
        move |deadline, _publish| {
            started.send(deadline).unwrap();
            wait.recv_timeout(Duration::from_secs(60)).unwrap();
        },
    )
    .unwrap();
    let deadline = observe.recv_timeout(Duration::from_secs(10)).unwrap();
    assert!(app
        .poll_capture(deadline - Duration::from_millis(1))
        .unwrap()
        .is_none());
    assert!(app
        .begin_capture_observed(id.clone(), current.clone(), false, false)
        .is_err());
    let record = app.poll_capture(deadline).unwrap().unwrap();
    let mut destination = stage(&mut app);
    destination.promote(&mut app);
    let next = capture_identity(
        uuid::Uuid::new_v4(),
        yinz_types::data::ClientId::new(19),
        app.connection_id,
    );
    // The stalled worker is still within its deadline, so this capture is handed back
    // at once with unavailable offers and no second reader.
    assert!(Instant::now() < deadline);
    app.begin_capture_observed(next.clone(), current.clone(), false, false)
        .unwrap();
    let subsequent = app.poll_capture(Instant::now()).unwrap().unwrap();
    assert_eq!(app.capture_workers.alive(), 1);

    // Past its deadline and reap margin, the stalled worker is wedged. A later capture
    // starts its own reader and records what that reader publishes.
    until("stalled worker wedged", || {
        (Instant::now() > deadline + REAP_MARGIN).then_some(())
    });
    let later = state_for("peer", uuid::Uuid::new_v4());
    let later_id = later.operation;
    let (release_later, wait_later) = std::sync::mpsc::channel();
    let (published, observe_later) = std::sync::mpsc::channel();
    app.start_clipboard_capture(
        app.connection_id,
        "peer".into(),
        later,
        move |deadline, publish| {
            publish(ClipboardRead::Complete(ClipboardState {
                memory: true,
                regular: ClipboardText::Text("later regular".into()),
                primary: ClipboardText::Text("later primary".into()),
            }));
            published.send(deadline).unwrap();
            wait_later.recv_timeout(Duration::from_secs(60)).unwrap();
        },
    )
    .unwrap();
    let later_deadline = observe_later.recv_timeout(Duration::from_secs(10)).unwrap();
    let later_record = app.poll_capture(later_deadline).unwrap().unwrap();
    assert_eq!(app.capture_workers.alive(), 2);

    // Two wedged workers fill the cap. The next capture is handed back unavailable.
    until("second worker wedged", || {
        (Instant::now() > later_deadline + REAP_MARGIN).then_some(())
    });
    let capped = state_for("peer", uuid::Uuid::new_v4());
    let capped_id = capped.operation;
    let (ran, never) = std::sync::mpsc::channel();
    app.start_clipboard_capture(app.connection_id, "peer".into(), capped, move |_, _| {
        ran.send(()).unwrap();
    })
    .unwrap();
    let capped_record = app
        .poll_capture(Instant::now() + Duration::from_secs(5))
        .unwrap()
        .unwrap();
    assert!(never.try_recv().is_err(), "capped capture started a reader");
    assert_eq!(app.capture_workers.alive(), 2);

    release.send(()).unwrap();
    release_later.send(()).unwrap();
    until("reader setup released", || {
        (app.capture_workers.alive() == 0).then_some(())
    });
    for (record, operation, target, regular) in [
        (record, id.operation, "local", None),
        (subsequent, next.operation, "peer", None),
        (later_record, later_id, "peer", Some("later regular")),
        (capped_record, capped_id, "peer", None),
    ] {
        yinz_client::update::resume::dispatch_resume(
            app.paths.clone(),
            &record.path(),
            |_, claim| {
                let value = serde_json::to_value(NativeResume::decode(&claim)?).unwrap();
                assert_eq!(value["operation"], operation.to_string());
                assert_eq!(value["target"]["name"], target);
                match regular {
                    Some(text) => {
                        assert_eq!(value["clipboard"]["regular"]["text"], text);
                        assert_eq!(value["clipboard"]["primary"]["text"], "later primary");
                    },
                    None => {
                        assert_eq!(value["clipboard"]["regular"], "indeterminate");
                        assert_eq!(
                            value["clipboard"]["primary"],
                            if cfg!(target_os = "linux") {
                                "indeterminate"
                            } else {
                                "unsupported"
                            }
                        );
                    },
                }
                Ok(0)
            },
        )
        .unwrap();
    }
    app.begin_capture_observed(next.clone(), current, false, false)
        .unwrap();
    until("subsequent capture completed", || {
        app.poll_capture(Instant::now()).unwrap()
    });
}

fn osc52(target: char, text: &str) -> String {
    use base64::Engine as _;
    format!(
        "\x1b]52;{target};{}\x07",
        base64::engine::general_purpose::STANDARD.encode(text)
    )
}

/// The next paste; a middle-button release still reaches the pane as a mouse event.
fn pasted(peer: &mut IpcReceiverWithContext<ClientToServerMsg>) -> String {
    loop {
        match peer.recv_client_msg().msg() {
            Some((ClientToServerMsg::Paste(chars), _)) => return chars,
            Some((
                ClientToServerMsg::Mouse { .. }
                | ClientToServerMsg::Action {
                    action: Action::MouseEvent { .. },
                    ..
                },
                _,
            )) => {},
            other => panic!("expected a paste, got {other:?}"),
        }
    }
}

#[test]
fn clipboard_updates_write_their_osc52_target_and_middle_click_follows_copy_clipboard() {
    use winit::event::DeviceId;
    use yinz_types::input::options::Clipboard as CopyClipboard;
    let mut app = switch_app(Default::default());
    let (source, mut peer) = switch_peer();
    app.sender = Some(source);
    // One update writing both selections applies both.
    let content = format!("{}{}", osc52('c', "regular α"), osc52('p', "primary 🦀"));
    app.handle_message(ServerToClientMsg::ClipboardUpdate { content }, || panic!())
        .unwrap();
    {
        let mut clipboard = app.clipboard.lock().unwrap();
        assert_eq!(clipboard.get().as_deref(), Some("regular α"));
        assert_eq!(clipboard.get_primary().as_deref(), Some("primary 🦀"));
    }
    let middle = |app: &mut App| {
        for state in [ElementState::Pressed, ElementState::Released] {
            app.event(
                WindowEvent::MouseInput {
                    device_id: DeviceId::dummy(),
                    state,
                    button: MouseButton::Middle,
                },
                || panic!(),
            )
            .unwrap();
        }
    };
    let shortcut = |app: &mut App| {
        app.key_pressed(
            &keyboard::Press::new(
                Key::Character("v".into()),
                ModifiersState::CONTROL | ModifiersState::SHIFT,
            ),
            false,
        )
        .unwrap();
    };
    let insert = |app: &mut App| {
        app.key_pressed(
            &keyboard::Press::new(Key::Named(NamedKey::Insert), ModifiersState::SHIFT),
            false,
        )
        .unwrap();
    };
    // Default configuration: every gesture pastes the regular clipboard.
    assert_eq!(app.middle_click_target, ClipboardTarget::Regular);
    middle(&mut app);
    assert_eq!(pasted(&mut peer), "regular α");
    // copy_clipboard primary: middle click pastes PRIMARY, where routed copies now go.
    let routed = Options {
        copy_clipboard: Some(CopyClipboard::Primary),
        ..Default::default()
    };
    app.middle_click_target = middle_click_target(&routed);
    assert_eq!(app.middle_click_target, ClipboardTarget::Primary);
    middle(&mut app);
    assert_eq!(pasted(&mut peer), "primary 🦀");
    shortcut(&mut app);
    assert_eq!(pasted(&mut peer), "regular α");
    insert(&mut app);
    assert_eq!(pasted(&mut peer), "regular α");
    // A routed copy followed by middle click round-trips in the same window.
    app.handle_message(
        ServerToClientMsg::ClipboardUpdate {
            content: osc52('p', "routed copy"),
        },
        || panic!(),
    )
    .unwrap();
    middle(&mut app);
    assert_eq!(pasted(&mut peer), "routed copy");
    assert_eq!(
        app.clipboard.lock().unwrap().get().as_deref(),
        Some("regular α")
    );
    let system = Options {
        copy_clipboard: Some(CopyClipboard::System),
        ..Default::default()
    };
    assert_eq!(middle_click_target(&system), ClipboardTarget::Regular);
}

#[test]
fn reloading_copy_clipboard_changes_the_middle_click_target() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("config.kdl");
    let opts = CliArgs {
        config: Some(path.clone()),
        config_dir: Some(directory.path().to_owned()),
        ..Default::default()
    };
    let config = |text: &str| {
        fs::write(&path, format!("terminal {{ system_fonts false; }}\n{text}")).unwrap();
    };
    let mut app = switch_app(opts.clone());
    for (text, expected) in [
        ("copy_clipboard \"primary\"\n", ClipboardTarget::Primary),
        ("copy_clipboard \"system\"\n", ClipboardTarget::Regular),
        ("", ClipboardTarget::Regular),
        ("copy_clipboard \"primary\"\n", ClipboardTarget::Primary),
    ] {
        config(text);
        app.reload().unwrap();
        assert_eq!(app.middle_click_target, expected, "{text:?}");
    }
}

#[test]
fn pane_grid_motion_distinguishes_compact_hits_and_revokes_fallback() {
    use yinz_types::{render_negotiation as caps, structured_render::*};
    let (mut app, mut peer) = open_local(CliArgs::default(), cli_window);
    let mut offer = caps::Offer::reader(None);
    offer.features |= caps::PANE_GRIDS;
    app.state.negotiate(offer.select(None).unwrap(), None);
    let geometry = GeometryRecord {
        panes: vec![PaneRect {
            cols: 3,
            rows: 1,
            ..Default::default()
        }],
    };
    let mut grids = PaneGrids {
        metrics: PaneMetrics {
            epoch: 1,
            revision: 1,
            normal: (8, 20),
            scaled: ScaledCells::compact((6, 16)),
        },
        panes: vec![PaneGrid {
            token: 7,
            size: (4, 1),
            scale: TextScale::COMPACT,
            cells: vec![WireCell::BLANK; 4],
            ..Default::default()
        }],
    };
    let frame = |seq, g: Option<&PaneGrids>| {
        let mut b = FrameBuilder::new(3, 1, seq);
        b.set_full_repaint(seq == 1);
        b.push_geometry(&geometry);
        if let Some(g) = g {
            b.push_pane_grids(g)
        }
        b.finish()
    };
    app.state.apply_frame(&frame(1, Some(&grids))).unwrap();
    for x in [4., 5., 6.] {
        point_at_pixel(&mut app, x, 0.);
    }
    for dx in [4, 6] {
        let ClientToServerMsg::PaneMouse(m) = peer.receive() else {
            panic!("expected precise motion")
        };
        assert_eq!((m.dx, m.token, m.event.position), (dx, 7, at(0, 0)));
    }
    // A second press identifies just the changed button, even with the first held.
    app.buttons.1 = true;
    left_button(&mut app, ElementState::Pressed);
    let ClientToServerMsg::PaneMouse(press) = peer.receive() else {
        panic!("expected precise press")
    };
    assert!(press.event.left && !press.event.right);
    assert_eq!(app.buttons, (true, true, false));
    point_at_pixel(&mut app, 6., 16.);
    let ClientToServerMsg::PaneMouse(drag) = peer.receive() else {
        panic!("expected held motion in padding")
    };
    assert_eq!(drag.event.event_type, MouseEventType::Motion);
    assert_eq!((drag.token, drag.dy), (7, 16));
    left_button(&mut app, ElementState::Released);
    let ClientToServerMsg::PaneMouse(release) = peer.receive() else {
        panic!("expected bound release in padding")
    };
    assert_eq!(release.event.event_type, MouseEventType::Release);
    assert!(release.event.left);
    assert_eq!((release.epoch, release.token, release.dy), (1, 7, 16));
    assert_eq!(grids.local(&geometry, release), None);
    app.buttons.1 = false;
    // The padding has no cell to hover, but the wheel and a press there reach the pane.
    point_at_pixel(&mut app, 7., 17.);
    app.mouse(MouseEventType::Press, (false, true, false, false))
        .unwrap();
    left_button(&mut app, ElementState::Pressed);
    left_button(&mut app, ElementState::Released);
    for kind in [
        MouseEventType::Press,
        MouseEventType::Press,
        MouseEventType::Release,
    ] {
        let ClientToServerMsg::PaneMouse(m) = peer.receive() else {
            panic!("expected input in padding")
        };
        assert_eq!((m.event.event_type, m.token, m.dy), (kind, 7, 17));
    }
    grids.metrics.epoch = 2;
    grids.panes[0] = PaneGrid {
        token: 8,
        ..Default::default()
    };
    app.state.apply_frame(&frame(2, Some(&grids))).unwrap();
    point_at_pixel(&mut app, 7., 0.);
    assert!(matches!(
        peer.receive(),
        ClientToServerMsg::PaneMouse(PaneMouse {
            epoch: 2,
            token: 8,
            ..
        })
    ));
    grids.panes[0].size = (4, 1);
    grids.panes[0].scale = yinz_types::structured_render::TextScale::COMPACT;
    assert!(app.state.apply_frame(&frame(3, Some(&grids))).is_err());
    app.state.apply_frame(&frame(3, None)).unwrap();
    point_at_pixel(&mut app, 0., 0.);
    assert!(sent_mouse(&mut app, &mut peer).is_empty());
}

#[test]
fn pane_grid_metrics_resend_on_stale_epoch_and_stop_on_echo() {
    use yinz_types::{render_negotiation as caps, structured_render::*};
    let (mut app, mut peer) = open_local(CliArgs::default(), cli_window);
    let mut offer = caps::Offer::reader(None);
    offer.features |= caps::PANE_GRIDS;
    app.state.negotiate(offer.select(None).unwrap(), None);
    let apply = |app: &mut App, seq, metrics| {
        let mut b = FrameBuilder::new(3, 1, seq);
        b.set_full_repaint(seq == 1);
        b.push_geometry(&GeometryRecord::default());
        b.push_pane_grids(&PaneGrids {
            metrics,
            panes: vec![],
        });
        app.state.apply_frame(&b.finish()).unwrap();
        app.sync_pane_metrics().unwrap();
    };
    for epoch in 1..=2 {
        apply(
            &mut app,
            epoch,
            PaneMetrics {
                epoch,
                ..Default::default()
            },
        );
        let ClientToServerMsg::PaneMetrics(m) = peer.receive() else {
            panic!("missing metrics")
        };
        assert_eq!((m.epoch, m.revision), (epoch, epoch));
        assert!(m.valid());
        app.sync_pane_metrics().unwrap();
        if epoch == 2 {
            apply(&mut app, 3, PaneMetrics { epoch: 3, ..m });
        }
    }
    left_button(&mut app, ElementState::Pressed);
    assert!(matches!(peer.receive(), ClientToServerMsg::PaneMouse(_)));
    app.settings.font_size = Some(384.0);
    app.update_fonts(4.0, 4.0);
    app.sync_pane_metrics().unwrap();
    assert!(!app.buttons.0);
    left_button(&mut app, ElementState::Released);
    let ClientToServerMsg::PaneMetrics(clamped) = peer.receive() else {
        panic!("missing clamped metrics")
    };
    assert_eq!(
        clamped.cell(yinz_types::structured_render::TextScale::COMPACT),
        clamped.normal
    );
    assert!(sent_mouse(&mut app, &mut peer).is_empty());
    apply(
        &mut app,
        4,
        PaneMetrics {
            epoch: 4,
            ..clamped
        },
    );
    app.settings.middle_click_paste = Some(false);
    let buttons = [MouseButton::Left, MouseButton::Right, MouseButton::Middle];
    for button in buttons {
        mouse_button(&mut app, button, ElementState::Pressed);
        assert!(matches!(peer.receive(), ClientToServerMsg::PaneMouse(_)));
    }
    app.settings.font_size = None;
    app.update_fonts(1.0, 1.0);
    app.sync_pane_metrics().unwrap();
    let ClientToServerMsg::PaneMetrics(reset) = peer.receive() else {
        panic!("missing reset metrics")
    };
    apply(&mut app, 5, PaneMetrics { epoch: 5, ..reset });
    // Screen already released the reporting terminal when the cell changed.
    point_at(&mut app, 0, 1);
    let ClientToServerMsg::PaneMouse(motion) = peer.receive() else {
        panic!("expected hover after zoom")
    };
    assert_eq!(motion.event.event_type, MouseEventType::Motion);
    assert!(!motion.event.left && !motion.event.right && !motion.event.middle);
    for button in buttons {
        mouse_button(&mut app, button, ElementState::Released);
    }
    assert!(sent_mouse(&mut app, &mut peer).is_empty());
}

#[test]
fn a_url_from_the_server_opens_even_if_clicks_on_links_do_not() {
    let mut app = switch_app(Default::default());
    let (sender, _peer) = switch_peer();
    app.sender = Some(sender);
    app.settings.open_links = Some(false);
    links::launch::forget_opened();
    for url in ["javascript:alert(1)", "https://example.com/a"] {
        let message = ServerToClientMsg::OpenUrl { url: url.into() };
        app.handle_message(message, || panic!()).unwrap();
    }
    let opened = links::launch::opened();
    assert_eq!(opened.len(), 1);
    assert_eq!(opened[0].1, "https://example.com/a");
}

#[test]
fn local_config_reload_survives_update_and_switch() {
    let (helper, mut app, mut peer) = Helper::new();
    let main = helper.path("custom.kdl");
    app.opts.config = Some(main.clone());
    app.opts.config_dir = Some(helper.path("layers"));
    let write = |padding| {
        fs::write(
            &main,
            format!("terminal {{ system_fonts false; padding {padding}; }}"),
        )
        .unwrap()
    };
    // This write precedes watcher registration, after the startup configuration was read.
    write(3);
    let (tx, wakes) = mpsc::channel();
    app.wake_reader = Arc::new(move |id| tx.send(id).is_ok());
    let _watch = app.watch_config().unwrap();
    let wait = |app: &mut App, padding| {
        pump_wakes(app, &wakes, "local padding", |app| {
            app.settings.padding == Some(padding)
        })
    };
    wait(&mut app, 3.0);
    peer.message(&mut app, ServerToClientMsg::ConfigFileUpdated);
    assert!(app.last_reload.is_none());

    peer.start(&mut app, "publish", publish());
    assert_eq!(peer.complete(&mut app, "publish"), value("publish"));
    write(5);
    wait(&mut app, 5.0);
    let mut next = stage(&mut app);
    next.message(&mut app, ServerToClientMsg::ConfigFileUpdated);
    write(7);
    next.promote(&mut app);
    assert_eq!(app.settings.padding, Some(7.0));
    pump_wakes(&mut app, &wakes, "coalesced local notification", |app| {
        app.last_reload.is_none()
    });

    fs::write(&main, "terminal {").unwrap();
    assert_eq!(
        wakes
            .recv_timeout(yinz_test_support::default_timeout())
            .unwrap(),
        CONFIG_WAKE
    );
    deliver_wake(&mut app, CONFIG_WAKE);
    assert_eq!(app.settings.padding, Some(7.0));
    write(9);
    wait(&mut app, 9.0);
    // An independent server notification still reapplies equal settings.
    app.last_reload.as_mut().unwrap().1 -= Duration::from_secs(3);
    app.reload().unwrap();
    assert!(matches!(app.last_reload, Some((ReloadSource::Server, _))));
}

#[test]
fn local_config_reload_drop_ins_without_main() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = switch_app(CliArgs {
        config_dir: Some(dir.path().to_owned()),
        ..Default::default()
    });
    let (tx, wakes) = mpsc::channel();
    app.wake_reader = Arc::new(move |id| tx.send(id).is_ok());
    let _watch = app.watch_config().unwrap();
    let wait = |app: &mut App, expected| {
        pump_wakes(app, &wakes, "background path", |app| {
            app.settings.background_image.as_deref() == expected
        })
    };
    let overlays = dir.path().join("config.d");
    let layer = overlays.join("image.kdl");
    let write = |path: &Path, image| {
        fs::write(
            path,
            format!("terminal {{ system_fonts false; background_image \"/{image}.png\"; }}"),
        )
        .unwrap()
    };
    assert_eq!(
        wakes
            .recv_timeout(yinz_test_support::default_timeout())
            .unwrap(),
        CONFIG_WAKE
    );
    deliver_wake(&mut app, CONFIG_WAKE);
    fs::create_dir(&overlays).unwrap();
    write(&layer, "one");
    wait(&mut app, Some("/one.png"));
    fs::write(&layer, "terminal {").unwrap();
    assert_eq!(
        wakes
            .recv_timeout(yinz_test_support::default_timeout())
            .unwrap(),
        CONFIG_WAKE
    );
    deliver_wake(&mut app, CONFIG_WAKE);
    assert_eq!(app.settings.background_image.as_deref(), Some("/one.png"));
    app.reload().unwrap();
    assert_eq!(app.settings.background_image.as_deref(), Some("/one.png"));
    assert!(load_native_config(&app.opts, &app.paths)
        .unwrap()
        .0
        .terminal
        .background_image
        .is_none());
    let replacement = overlays.join("next");
    write(&replacement, "two");
    fs::rename(replacement, &layer).unwrap();
    wait(&mut app, Some("/two.png"));
    write(&dir.path().join("config.kdl"), "main");
    fs::remove_file(layer).unwrap();
    wait(&mut app, Some("/main.png"));
}

#[test]
fn local_config_reload_keeps_pending_fonts() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("config.kdl"), "terminal { padding 11; }").unwrap();
    let mut app = switch_app(CliArgs {
        config_dir: Some(dir.path().to_owned()),
        ..Default::default()
    });
    let (tx, wakes) = mpsc::channel();
    app.wake_reader = Arc::new(move |id| tx.send(id).is_ok());
    let (release, blocked) = mpsc::channel();
    app.reload_with(ReloadSource::Local, move || {
        blocked
            .recv_timeout(yinz_test_support::default_timeout())
            .is_ok()
    })
    .unwrap();
    assert!(app.font_reload.is_some());
    app.reload().unwrap();
    release.send(()).unwrap();
    pump_wakes(&mut app, &wakes, "original font refresh", |app| {
        app.settings.padding == Some(11.0)
    });
}

/// The mouse messages sent so far, with everything that says where in the cell the pointer was.
fn sent_pointer(app: &mut App, peer: &mut Peer) -> Vec<ClientToServerMsg> {
    peer.message(
        app,
        ServerToClientMsg::UpdateRequest(Request {
            token: MOUSE_SENTINEL.into(),
            request: poll("no-such-update-job"),
        }),
    );
    let mut sent = Vec::new();
    loop {
        match peer.receive() {
            ClientToServerMsg::UpdateReply(reply) if reply.token == MOUSE_SENTINEL => return sent,
            message => sent.push(message),
        }
    }
}

#[test]
fn mouse_events_carry_their_offset_in_the_cell_without_pane_grids() {
    use crate::emulation::screen_buffer::TermSize;
    use yinz_types::pointer::PointerOffset;
    let (mut app, mut peer) = open_local(CliArgs::default(), cli_window);
    let metrics = app.cache.metrics();
    let cell = (metrics.width as u16, metrics.height as u16);
    let TermSize { rows, cols } = app.state.size();
    let corner = at(rows as i32 - 1, cols as u16 - 1);
    let (right, bottom) = (
        cols as f64 * f64::from(metrics.width),
        rows as f64 * f64::from(metrics.height),
    );
    point_at_pixel(&mut app, 2.0, 3.0);
    point_at_pixel(&mut app, right - 1.0, bottom - 1.0);
    left_button(&mut app, ElementState::Pressed);
    left_button(&mut app, ElementState::Released);
    let offset = |place| PointerOffset::new(place, cell).unwrap();
    let last = offset((cell.0 - 1, cell.1 - 1));
    assert_eq!(
        sent_pointer(&mut app, &mut peer),
        [
            (MouseEvent::new_buttonless_motion(at(0, 0)), offset((2, 3))),
            (MouseEvent::new_buttonless_motion(corner), last),
            (MouseEvent::new_left_press_event(corner), last),
            (MouseEvent::new_left_release_event(corner), last),
        ]
        .map(|(event, offset)| ClientToServerMsg::Mouse { event, offset })
    );
    // Past the grid the pointer is in no cell, and a drag still says that it moves.
    left_button(&mut app, ElementState::Pressed);
    sent_pointer(&mut app, &mut peer);
    for past in [1.0, 2.0] {
        point_at_pixel(&mut app, right - 1.0, bottom + past);
        assert_eq!(
            sent_pointer(&mut app, &mut peer),
            [ClientToServerMsg::Action {
                action: Action::MouseEvent {
                    event: MouseEvent::new_left_motion_event(corner)
                },
                terminal_id: None,
                client_id: None,
                is_cli_client: false,
            }]
        );
    }
}

#[test]
fn mouse_motion_inside_a_cell_is_sent_only_while_the_session_wants_it() {
    use yinz_types::pointer::{PixelMotion, PointerOffset, WantedMotion};
    let (mut app, mut peer) = open_local(CliArgs::default(), cli_window);
    let metrics = app.cache.metrics();
    let cell = (metrics.width as u16, metrics.height as u16);
    let offset = |dx| PointerOffset::new((dx, 0), cell).unwrap();
    let hover = MouseEvent::new_buttonless_motion(at(0, 0));
    for x in [1., 2., 3.] {
        point_at_pixel(&mut app, x, 0.);
    }
    assert_eq!(sent_pointer(&mut app, &mut peer).len(), 1);
    peer.message(
        &mut app,
        ServerToClientMsg::SetPixelMotion(WantedMotion::Pixels),
    );
    point_at_pixel(&mut app, 2., 0.);
    left_button(&mut app, ElementState::Pressed);
    for x in [3., 4.] {
        point_at_pixel(&mut app, x, 0.);
    }
    let held = MouseEvent::new_left_motion_event(at(0, 0));
    assert_eq!(
        sent_pointer(&mut app, &mut peer),
        [
            ClientToServerMsg::PixelMotion(PixelMotion::Cell {
                event: hover,
                offset: offset(2)
            }),
            ClientToServerMsg::Mouse {
                event: MouseEvent::new_left_press_event(at(0, 0)),
                offset: offset(2)
            },
            // A click that slips by a pixel is no drag to a program that gets cell reports.
            ClientToServerMsg::PixelMotion(PixelMotion::Cell {
                event: held,
                offset: offset(3)
            }),
            ClientToServerMsg::PixelMotion(PixelMotion::Cell {
                event: held,
                offset: offset(4)
            }),
        ]
    );
    peer.message(
        &mut app,
        ServerToClientMsg::SetPixelMotion(WantedMotion::PastGrid),
    );
    point_at_pixel(&mut app, 5., 0.);
    assert!(
        sent_pointer(&mut app, &mut peer).is_empty(),
        "a selection scrolls by motion past the grid alone"
    );
}

#[test]
fn mouse_motion_inside_a_pane_grid_cell_keeps_its_target() {
    use yinz_types::pointer::{PixelMotion, WantedMotion};
    use yinz_types::{render_negotiation as caps, structured_render::*};
    let (mut app, mut peer) = open_local(CliArgs::default(), cli_window);
    let mut offer = caps::Offer::reader(None);
    offer.features |= caps::PANE_GRIDS;
    app.state.negotiate(offer.select(None).unwrap(), None);
    let mut frame = FrameBuilder::new(3, 1, 1);
    frame.set_full_repaint(true);
    frame.push_geometry(&GeometryRecord {
        panes: vec![PaneRect {
            cols: 3,
            rows: 1,
            ..Default::default()
        }],
    });
    frame.push_pane_grids(&PaneGrids {
        metrics: PaneMetrics {
            epoch: 1,
            revision: 1,
            normal: (8, 20),
            scaled: ScaledCells::compact((6, 16)),
        },
        panes: vec![PaneGrid {
            token: 7,
            size: (4, 1),
            scale: TextScale::COMPACT,
            cells: vec![WireCell::BLANK; 4],
            ..Default::default()
        }],
    });
    app.state.apply_frame(&frame.finish()).unwrap();
    point_at_pixel(&mut app, 1., 0.);
    point_at_pixel(&mut app, 2., 0.);
    assert!(matches!(
        sent_pointer(&mut app, &mut peer)[..],
        [ClientToServerMsg::PaneMouse(PaneMouse { dx: 1, .. })]
    ));
    peer.message(
        &mut app,
        ServerToClientMsg::SetPixelMotion(WantedMotion::Pixels),
    );
    point_at_pixel(&mut app, 3., 4.);
    // The next cell of the pane's own grid is an ordinary motion.
    point_at_pixel(&mut app, 6., 4.);
    let sent = sent_pointer(&mut app, &mut peer);
    assert!(
        matches!(
            sent[..],
            [
                ClientToServerMsg::PixelMotion(PixelMotion::Pane(PaneMouse {
                    token: 7,
                    dx: 3,
                    dy: 4,
                    ..
                })),
                ClientToServerMsg::PaneMouse(PaneMouse {
                    token: 7,
                    dx: 6,
                    ..
                }),
            ]
        ),
        "{sent:?}"
    );
}

#[test]
fn window_visibility_is_sent_when_it_changes_and_the_session_can_take_it() {
    use yinz_types::render_negotiation as caps;
    for agreed in [true, false] {
        let (mut app, mut peer) = open_local(CliArgs::default(), cli_window);
        let mut offer = caps::Offer::reader(None);
        if !agreed {
            offer.features &= !caps::WINDOW_VISIBILITY;
        }
        app.state.negotiate(offer.select(None).unwrap(), None);
        for (occluded, sent) in [(false, false), (true, true), (true, false), (false, true)] {
            app.event(WindowEvent::Occluded(occluded), || panic!())
                .unwrap();
            if agreed && sent {
                assert_eq!(
                    peer.receive(),
                    ClientToServerMsg::WindowVisibility { visible: !occluded }
                );
            }
            assert!(sent_mouse(&mut app, &mut peer).is_empty());
        }
        // The focus shows a window that no event unobscured.
        app.event(WindowEvent::Occluded(true), || panic!()).unwrap();
        app.event(WindowEvent::Focused(true), || panic!()).unwrap();
        if agreed {
            for visible in [false, true] {
                assert_eq!(
                    peer.receive(),
                    ClientToServerMsg::WindowVisibility { visible }
                );
            }
        }
        assert!(sent_mouse(&mut app, &mut peer).is_empty());
    }
}

#[test]
fn window_visibility_is_followed_without_a_session() {
    let mut app = switch_app(CliArgs::default());
    app.sender = None;
    app.connection_geometry.received_frame = false;
    app.event(WindowEvent::Occluded(true), || panic!()).unwrap();
    assert!(!app.window_visibility.is_visible());
    app.startup_error = Some("no session".into());
    app.event(WindowEvent::Occluded(false), || panic!())
        .unwrap();
    assert!(app.window_visibility.is_visible());
    app.event(WindowEvent::Occluded(true), || panic!()).unwrap();
    assert!(!app.window_visibility.is_visible());
}

/// X11 sends nothing for a minimized window.
#[test]
fn window_visibility_reads_the_minimized_state_while_unfocused() {
    use crate::window::visibility::WindowVisibility;
    let start = Instant::now();
    let at = |ms| start + Duration::from_millis(ms);
    let never = || panic!("read too early");

    let mut window = WindowVisibility::default();
    window.focused(false, false, start);
    assert_eq!(window.due(), None, "this platform reports it");

    window.focused(false, true, start);
    assert_eq!(window.due(), Some(at(100)));
    window.check(at(99), never);
    window.check(at(100), || Some(false));
    assert!(window.is_visible());

    // It can be minimized and come back later, without the focus or any event.
    assert_eq!(window.due(), Some(at(1100)));
    window.check(at(1099), never);
    window.check(at(1100), || Some(false));
    assert!(window.is_visible());
    window.check(at(2100), || Some(true));
    assert!(!window.is_visible());
    window.check(at(3100), || Some(false));
    assert!(window.is_visible());
    assert_eq!(window.due(), Some(at(4100)));

    window.focused(false, true, start);
    window.check(at(100), || Some(true));
    window.occluded(false);
    assert!(window.is_visible(), "only a mapped window is unobscured");

    window.focused(false, true, start);
    window.check(at(100), || Some(true));
    assert!(!window.is_visible());
    window.focused(true, true, at(200));
    assert!(window.is_visible());
    assert_eq!(window.due(), None);

    // One that cannot be read keeps what was known.
    window.focused(false, true, start);
    window.check(at(100), || None);
    assert!(window.is_visible());
}
