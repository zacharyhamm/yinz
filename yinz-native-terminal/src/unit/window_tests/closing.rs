//! A window whose write fails while the server is ending its attachment. The peer closes its
//! read half before it writes `Exit`, as the server does when it detaches a client.
use super::*;
use interprocess::os::unix::uds_local_socket::Stream as UdsStream;
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use yinz_ipc::ipc::IpcSenderWithContext;

/// The window's production reader over a real socket, with the server's end scripted.
struct Attached {
    app: App,
    wakes: Receiver<u64>,
    stream: UnixStream,
    server: IpcSenderWithContext<ServerToClientMsg>,
}

fn frame(seq: u64) -> ServerToClientMsg {
    let mut frame = yinz_types::structured_render::FrameBuilder::new(18, 2, seq);
    frame.set_full_repaint(true);
    ServerToClientMsg::RenderFrame {
        frame: frame.finish(),
    }
}

fn exit(exit_reason: ExitReason) -> ServerToClientMsg {
    ServerToClientMsg::Exit { exit_reason }
}

impl Attached {
    /// A window that has shown its first frame, or one that waits for it.
    fn new(endpoint: session::Endpoint, received_frame: bool) -> Self {
        let mut config = Config::default();
        config.terminal.system_fonts = Some(false);
        let (wake, wakes) = mpsc::channel();
        let mut app = App::new(
            crate::testing::paths(),
            TerminalArgs {
                rows: Some(2),
                cols: Some(18),
                ..Default::default()
            },
            CliArgs::default(),
            (config, Options::default()),
            Arc::new(move |id| wake.send(id).is_ok()),
            Clipboard::in_memory,
        )
        .unwrap();
        app.splash = None;
        app.show_errors = true;
        let (local, stream) = UnixStream::pair().unwrap();
        let sender = IpcSenderWithContext::new(UdsStream::from(local).into());
        app.open_connection(
            Some(session::Connection {
                receiver: sender.get_receiver().unwrap(),
                sender: Arc::new(Mutex::new(sender)),
                endpoint,
                name: "work".into(),
                write_timeout: None,
                indexed: false,
                named_startup: false,
            }),
            Host::Embedding,
        )
        .unwrap();
        app.handshake = session::Handshake::Selected(Default::default(), None);
        app.connection_geometry.received_frame = received_frame;
        let server = IpcSenderWithContext::new(UdsStream::from(stream.try_clone().unwrap()).into());
        Self {
            app,
            wakes,
            stream,
            server,
        }
    }

    fn remote() -> Self {
        let mut attached = Self::new(session::Endpoint::Forwarded(Some("host".into())), true);
        attached.app.recovery = Some(recovery::Recovery::new(
            "host".into(),
            Arc::new(|_, _, _| panic!("this test starts no reattachment")),
        ));
        attached
    }

    fn stop_reading(&self) {
        self.stream.shutdown(Shutdown::Read).unwrap();
    }

    fn write(&mut self, message: ServerToClientMsg) {
        self.server.send_server_msg(message).unwrap();
    }

    /// End the stream, as the server does once its writer finished.
    fn close(&self) {
        self.stream.shutdown(Shutdown::Both).unwrap();
    }

    /// Dispatch the reader's next message as the event loop does. Whether the window exited.
    fn dispatch(&mut self) -> bool {
        let id = self
            .wakes
            .recv_timeout(yinz_test_support::default_timeout())
            .unwrap();
        let mut exited = false;
        self.app.dispatch_user_event(id, || exited = true);
        exited
    }

    fn input(&self) -> Result<()> {
        self.app.send(ClientToServerMsg::Paste("input".into()))
    }
}

/// The window acknowledges a frame after the server stopped reading, on its first frame and
/// later. The detach is behind that frame, so it is never queued when the write fails.
#[test]
fn detach_behind_an_unacknowledged_frame_ends_the_window_normally() {
    for received_frame in [false, true] {
        for reason in [ExitReason::Normal, ExitReason::KickedByHost] {
            let mut attached = Attached::new(session::Endpoint::Local, received_frame);
            attached.stop_reading();
            for seq in 1..=4 {
                attached.write(frame(seq));
            }
            attached.write(exit(reason));
            attached.close();
            assert!(attached.dispatch(), "the detach ends the window");
            assert!(attached.app.error.is_none(), "{:?}", attached.app.error);
            assert!(attached.app.startup_error.is_none());
        }
    }
}

/// The server's reason leaves its writer only after the window's write already failed.
#[test]
fn reason_written_after_the_failed_write_decides_how_the_window_ends() {
    for (reason, expected) in [
        (ExitReason::Normal, None),
        (
            ExitReason::Error("out of panes".into()),
            Some("out of panes"),
        ),
    ] {
        let mut attached = Attached::new(session::Endpoint::Local, true);
        attached.stop_reading();
        let error = attached.input().unwrap_err();
        assert!(error.is::<session::SendFailed>(), "{error:#}");
        attached.write(exit(reason));
        let mut exited = false;
        attached.app.fail_with(error, || exited = true);
        assert!(exited);
        let shown = attached.app.error.map(|error| format!("{error:#}"));
        assert_eq!(shown.as_deref(), expected);
    }
}

#[test]
fn closed_connection_without_a_reason_still_reports_the_failed_write() {
    let mut attached = Attached::new(session::Endpoint::Local, true);
    attached.close();
    let error = attached.input().unwrap_err();
    let expected = format!("{error:#}");
    let mut exited = false;
    attached.app.fail_with(error, || exited = true);
    assert!(exited);
    assert_eq!(format!("{:#}", attached.app.error.unwrap()), expected);
}

/// A server that stops reading but neither explains nor hangs up holds the window only for
/// the grace period, and only once.
#[test]
fn silent_server_holds_a_failed_write_for_one_grace_period() {
    let mut attached = Attached::new(session::Endpoint::Local, true);
    attached.stop_reading();
    let error = attached.input().unwrap_err();
    let started = Instant::now();
    assert!(attached.app.server_end_after(&error).is_none());
    assert!(started.elapsed() >= session::CLOSED_WRITE_EXIT_GRACE);
    // Admission is closed, so nothing is left to wait for.
    let messages = attached.app.messages.as_ref().unwrap();
    assert!(messages
        .recv_until(Instant::now() + Duration::from_secs(3600))
        .is_none());
}

/// A detached remote window must not reattach to the session that just detached it.
#[test]
fn remote_detach_behind_a_failed_write_does_not_reconnect() {
    let mut attached = Attached::remote();
    attached.stop_reading();
    attached.input().unwrap();
    attached.write(ServerToClientMsg::RenamedSession {
        name: "renamed".into(),
    });
    for seq in 1..=3 {
        attached.write(frame(seq));
    }
    attached.write(exit(ExitReason::Normal));
    attached.app.take_write_loss(Instant::now());
    assert!(attached.app.exit_requested && !attached.app.recovering());
    assert!(attached.app.error.is_none(), "{:?}", attached.app.error);
    assert_eq!(attached.app.session_label(), "renamed");
}

#[test]
fn remote_connection_that_really_dropped_still_reconnects() {
    let mut attached = Attached::remote();
    attached.write(ServerToClientMsg::RenamedSession {
        name: "renamed".into(),
    });
    attached.close();
    attached.input().unwrap();
    attached.app.take_write_loss(Instant::now());
    assert!(attached.app.recovering() && !attached.app.exit_requested);
    assert!(attached.app.error.is_none() && attached.app.startup_error.is_none());
    assert_eq!(attached.app.session_label(), "renamed");
}

/// A write that timed out says nothing about the server, so recovery does not wait for it.
#[test]
fn remote_write_timeout_reconnects_without_reading_on() {
    let mut attached = Attached::remote();
    let error = std::io::Error::from(std::io::ErrorKind::WouldBlock);
    let error = session::mark_send_failure(error.into());
    assert!(attached.app.server_end_after(&error).is_none());
    attached.app.write_failed(error).unwrap();
    // Reading on would have closed admission.
    attached.write(frame(1));
    assert!(!attached.dispatch());
    assert!(attached.app.recovering());
}

/// The same holds for a reattachment that the server ends while the window confirms it.
#[test]
fn staged_reattachment_detached_during_confirmation_does_not_retry() {
    let mut attached = Attached::remote();
    if let Some(recovery) = &mut attached.app.recovery {
        recovery.reattach = Arc::new(|_, _, _| Err(anyhow!("replaced by the test")));
    }
    let now = Instant::now();
    // The first attachment's socket and reader become the staged ones.
    let sender = attached.app.sender.take();
    let messages = attached.app.messages.take().unwrap();
    attached.app.lose_connection("lost".into(), now);
    attached.app.recovery_tick(now, SystemTime::now());
    let pending = attached.app.pending_switch.as_mut().unwrap();
    pending.handshake = session::Handshake::Selected(Default::default(), None);
    pending.opening = None;
    pending.sender = sender;
    pending.messages = messages;

    attached.stop_reading();
    let error = attached
        .app
        .pending_switch
        .as_ref()
        .unwrap()
        .report_ready(None, true, Some(1))
        .map(drop)
        .unwrap_err();
    attached.write(frame(1));
    attached.write(exit(ExitReason::KickedByHost));
    attached.app.pending_failed(error, now);
    assert!(attached.app.exit_requested && attached.app.pending_switch.is_none());
    assert!(attached.app.error.is_none(), "{:?}", attached.app.error);
}
