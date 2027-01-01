use super::*;
use crate::window::local_entry_test::route;
use interprocess::os::unix::uds_local_socket::Stream as UdsStream;
use std::os::unix::net::{UnixListener, UnixStream};
use yinz_client::update::resume::dispatch_resume;
use yinz_ipc::ipc::{IpcReceiverWithContext, IpcRecv, IpcSenderWithContext};
use yinz_runtime::{paths::PathInputs, RuntimePaths};
use yinz_types::{
    render_negotiation as caps,
    structured_render::{FrameBuilder, WireCell},
    update_client::{NativeBaselineHeader, NativeControlKind},
};

struct Server {
    rx: IpcReceiverWithContext<ClientToServerMsg>,
    tx: IpcSenderWithContext<ServerToClientMsg>,
}

impl Server {
    fn new(stream: UnixStream) -> Self {
        let rx = IpcReceiverWithContext::<ClientToServerMsg>::new(UdsStream::from(stream).into());
        rx.set_recv_timeout(Some(Duration::from_secs(10))).unwrap();
        let tx = rx.get_sender().unwrap();
        Self { rx, tx }
    }

    fn receive(&mut self) -> ClientToServerMsg {
        match self.rx.recv_client_msg() {
            IpcRecv::Msg(message, _) => message,
            _ => panic!("expected a client message"),
        }
    }

    fn control(&mut self) -> NativeControlKind {
        loop {
            if let ClientToServerMsg::NativeUpdateControl(control) = self.receive() {
                return control.control;
            }
        }
    }

    /// Pump the app's active connection until it sends a message `wanted` accepts. The
    /// app's reader thread delivers asynchronously, so neither side may block alone.
    fn pump_until<T>(
        &mut self,
        app: &mut App,
        what: &str,
        mut wanted: impl FnMut(ClientToServerMsg) -> Option<T>,
    ) -> T {
        self.rx
            .set_recv_timeout(Some(Duration::from_millis(5)))
            .unwrap();
        let end = Instant::now() + Duration::from_secs(30);
        let found = loop {
            app.receive_active_message(Instant::now(), || {});
            match self.rx.recv_client_msg() {
                IpcRecv::Msg(message, _) => {
                    if let Some(found) = wanted(message) {
                        break found;
                    }
                },
                IpcRecv::Idle => {},
                _ => panic!("the app closed its connection while waiting for {what}"),
            }
            assert!(Instant::now() < end, "timed out waiting for {what}");
        };
        self.rx
            .set_recv_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        found
    }

    fn send(&mut self, message: ServerToClientMsg) {
        self.tx.send_server_msg(message).unwrap();
    }
}

fn frame(cols: u16, rows: u16, text: &str) -> Vec<u8> {
    let mut builder = FrameBuilder::new(cols, rows, 1);
    builder.set_full_repaint(true);
    let cells: Vec<_> = text
        .chars()
        .map(|ch| WireCell {
            ch: ch as u32,
            ..WireCell::BLANK
        })
        .collect();
    builder.push_row(0, 0, &cells);
    builder.finish()
}

fn connected() -> ServerToClientMsg {
    ServerToClientMsg::Connected {
        native_render_revision: Some(caps::REVISION),
        warp_companions: false,
        warp_held_terminals: false,
        warp_agent_tracking: false,
        warp_pane_metadata: false,
        warp_terminal_state: 0,
        signal_quit: true,
        window_visibility: false,
        update_protocol: 0,
        server_version: String::new(),
        server_host: String::new(),
    }
}

fn row_text(app: &App, cols: usize) -> String {
    (0..cols)
        .map(|col| app.state.screen().text_at(0, col))
        .collect()
}

/// Run `exercise` with a reopened App holding a claim on a real private record.
/// The wakes the app's reader threads post, in order, for the test to deliver through
/// `dispatch_user_event` exactly as the event loop's `user_event` does.
type Wakes = mpsc::Receiver<u64>;

fn with_reopened(
    exercise: impl FnOnce(&mut App, Server, UnixListener, PathBuf, NativeGrant, &Wakes),
) {
    let root = tempfile::tempdir_in("/tmp").unwrap();
    let paths = Arc::new(RuntimePaths::resolve(&PathInputs::for_root(root.path())).unwrap());
    let record = route::resume_state().write(&paths).unwrap();
    let path = record.path();
    // The capturing window hands the record to the reopened process.
    std::mem::forget(record);
    let socket = root.path().join("session");
    let listener = UnixListener::bind(&socket).unwrap();
    let (wake, wakes) = mpsc::channel();
    dispatch_resume(paths.clone(), &path, |paths, claim| {
        let state = NativeResume::decode(&claim)?;
        let grant = state.grant.clone().unwrap();
        let config = Config {
            terminal: state.settings.clone(),
            ..Default::default()
        };
        let mut app = App::new(
            paths,
            TerminalArgs::default(),
            CliArgs::default(),
            (config, Options::default()),
            Arc::new(move |id| wake.send(id).is_ok()),
            Clipboard::in_memory,
        )?;
        let (local, remote) = UnixStream::pair().unwrap();
        app.install_reopen(
            state,
            grant.clone(),
            super::Record::Claim(claim),
            super::Transport::Local {
                stream: UdsStream::from(local).into(),
                socket: socket.clone(),
            },
        );
        app.last_measured_geometry = Some(Geometry {
            cell: SizeInPixels {
                width: 8,
                height: 18,
            },
            grid: Size { cols: 30, rows: 10 },
        });
        exercise(
            &mut app,
            Server::new(remote),
            listener,
            path.clone(),
            grant,
            &wakes,
        );
        Ok(0)
    })
    .unwrap();
}

/// Deliver the reader threads' wakes through `dispatch_user_event` until `ready` holds, so
/// the provisional reader's wake id must reach `reopen_wake` the way the event loop routes it.
fn wake_until<T>(
    app: &mut App,
    wakes: &Wakes,
    what: &str,
    mut ready: impl FnMut(&mut App) -> Option<T>,
) -> T {
    let end = Instant::now() + Duration::from_secs(30);
    loop {
        if let Some(value) = ready(app) {
            return value;
        }
        let id = wakes
            .recv_timeout(end.saturating_duration_since(Instant::now()))
            .unwrap_or_else(|_| panic!("timed out waiting for {what}"));
        let mut exited = false;
        app.dispatch_user_event(id, || exited = true);
        app.exit_requested |= exited;
    }
}

#[test]
fn native_resume_window_applies_the_baseline_then_promotes_and_consumes() {
    with_reopened(|app, mut provisional, listener, record, grant, wakes| {
        let mut clipboard = app.clipboard.lock().unwrap();
        assert_eq!(clipboard.get().as_deref(), Some("regular 🦀\nclipboard"));
        assert_eq!(clipboard.get_primary().as_deref(), Some("primary"));
        drop(clipboard);
        assert_eq!(app.zoom, 1.5);

        app.start_reopen().unwrap();
        let ClientToServerMsg::AttachClient { cli_assets, .. } = provisional.receive() else {
            panic!("expected the provisional opening");
        };
        assert_eq!(cli_assets.native_resume, Some(grant.claim.clone()));
        assert_eq!(cli_assets.terminal_window_size, Size { cols: 30, rows: 10 });
        assert_eq!(cli_assets.over_ssh, Some(false), "a local reopening");
        assert!(
            !cli_assets.supports_session_requests
                && !cli_assets.supports_remote_session_listing
                && !cli_assets.supports_reserved_local_bookmark,
            "the provisional attachment is not interactive"
        );
        provisional.send(ServerToClientMsg::NativeUpdateGrant(grant.clone()));
        let measurement = wake_until(app, wakes, "measurement", |app| {
            app.reopen
                .as_ref()
                .and_then(|reopen| reopen.driver.as_ref())
                .and_then(|driver| driver.measured())
        });
        assert_eq!(
            provisional.control(),
            NativeControlKind::Measure(measurement)
        );
        assert_eq!(
            (
                measurement.cols,
                measurement.rows,
                measurement.window_pixels,
                measurement.cell_pixels
            ),
            (30, 10, Some([240, 180]), Some([8, 18]))
        );
        let header = NativeBaselineHeader {
            grant: grant.clone(),
            measurement,
            sequence: 1,
            receipt: uuid::Uuid::new_v4(),
            tab: yinz_types::internal_ids::TabId::new(1),
            pane: yinz_types::pane_id::PaneId::Terminal(yinz_types::internal_ids::TerminalId::new(
                2,
            )),
        };
        provisional.send(ServerToClientMsg::NativeUpdateBaseline {
            header: header.clone(),
            frame: frame(30, 10, "BASELINE"),
        });
        wake_until(app, wakes, "promotion", |app| {
            app.reopen
                .as_ref()
                .is_some_and(|reopen| reopen.promoted)
                .then_some(())
        });
        assert!(row_text(app, 30).starts_with("BASELINE"));
        assert!(!app.connection_geometry.received_frame);
        assert_eq!(
            provisional.control(),
            NativeControlKind::Ack {
                measurement: measurement.revision,
                sequence: 1,
                receipt: header.receipt,
            }
        );
        let (promotion, _) = listener.accept().unwrap();
        let mut ordinary = Server::new(promotion);
        let ClientToServerMsg::AttachClient { cli_assets, .. } = ordinary.receive() else {
            panic!("expected the ticketed opening");
        };
        assert_eq!(cli_assets.native_resume, None);
        assert_eq!(cli_assets.native_update, None);
        assert_eq!(cli_assets.over_ssh, Some(false));
        assert!(cli_assets.supports_session_requests && cli_assets.supports_remote_session_listing);
        assert!(
            cli_assets.supports_session_requests && cli_assets.supports_reserved_local_bookmark
        );
        assert_eq!(
            cli_assets.native_promotion,
            Some(yinz_types::update_client::NativePromotion::acknowledging(
                &header
            ))
        );
        assert_eq!(
            cli_assets.update_resume,
            Some((grant.operation.clone(), grant.source_client))
        );
        assert!(record.exists(), "the record stays until the promoted frame");

        ordinary.send(connected());
        let offer = ordinary.pump_until(app, "the render offer", |message| match message {
            ClientToServerMsg::NativeRenderRequest(caps::Request::Offer(offer)) => Some(offer),
            _ => None,
        });
        assert!(
            offer.features & caps::PANE_ASSOCIATIONS != 0,
            "capture-ready opening"
        );
        ordinary.send(ServerToClientMsg::NativeRenderResult(
            caps::Decision::Selected(offer.select(None).unwrap()),
        ));
        ordinary.send(ServerToClientMsg::RenderFrame {
            frame: frame(30, 10, "ORDINARY"),
        });
        let end = Instant::now() + Duration::from_secs(30);
        while app.reopen.is_some() {
            app.receive_active_message(Instant::now(), || {});
            assert!(Instant::now() < end, "promoted frame never applied");
            std::thread::park_timeout(Duration::from_millis(2));
        }
        assert!(row_text(app, 30).starts_with("ORDINARY"));
        assert!(!record.exists(), "the promoted window consumes its record");
        assert!(!record.parent().unwrap().exists());
        assert!(provisional.rx.recv_client_msg().is_eof());
        assert!(app.error.is_none());
    });
}

#[test]
fn native_resume_window_refusal_after_presenting_consumes_the_spent_record() {
    with_reopened(|app, mut provisional, _listener, record, _grant, wakes| {
        app.start_reopen().unwrap();
        provisional.receive();
        provisional.send(ServerToClientMsg::Exit {
            exit_reason: ExitReason::Error(
                "native resume has no authorized destination attachment".into(),
            ),
        });
        wake_until(app, wakes, "refusal", |app| {
            app.reopen.is_none().then_some(())
        });
        let error = format!("{:#}", app.error.as_ref().unwrap());
        assert!(
            error.contains("Reattach with `yinz terminal -- active`"),
            "{error}"
        );
        assert!(
            error.contains("no authorized destination attachment"),
            "{error}"
        );
        assert!(!record.exists(), "a spent claim cannot be retried");
    });
}

#[test]
fn native_resume_window_closed_before_presenting_keeps_the_record() {
    with_reopened(|app, _provisional, _listener, record, _grant, _wakes| {
        assert!(app.cancel_reopen());
        assert_eq!(app.cancelled, Some(yinz_client::INTERRUPTED_EXIT_STATUS));
        assert!(record.exists(), "an unpresented claim stays available");
    });
}

#[test]
fn native_resume_window_closed_after_presenting_cancels_and_consumes() {
    with_reopened(|app, mut provisional, _listener, record, grant, wakes| {
        app.start_reopen().unwrap();
        provisional.receive();
        provisional.send(ServerToClientMsg::NativeUpdateGrant(grant));
        wake_until(app, wakes, "grant", |app| {
            app.reopen
                .as_ref()
                .and_then(|reopen| reopen.driver.as_ref())
                .is_some_and(|driver| driver.granted())
                .then_some(())
        });
        assert!(matches!(
            provisional.control(),
            NativeControlKind::Measure(_)
        ));
        assert!(app.cancel_reopen());
        assert_eq!(provisional.control(), NativeControlKind::Cancel);
        assert!(!record.exists());
    });
}

#[test]
fn native_hooks_reach_a_v3_reopen_and_end_it_before_promotion() {
    if yinz_test_support::reexec_test() {
        return;
    }
    for ending in route::Ending::ALL {
        let root = tempfile::tempdir_in("/tmp").unwrap();
        let paths = Arc::new(RuntimePaths::resolve(&PathInputs::for_root(root.path())).unwrap());
        let state = route::resume_state();
        let _session = route::answer_probe(&paths, &state);
        let record = state.write(&paths).unwrap();
        let path = record.path();
        // The capturing window hands the record to the reopened process.
        std::mem::forget(record);
        let ended = route::enter(
            || {
                dispatch_resume(paths, &path, |paths, claim| {
                    crate::reopen_native(paths, claim, route::HOOKS)
                })
            },
            move |app, wakes| {
                route::assert_hooked(app);
                assert!(app.reopen.is_some());
                ending.drive(app, wakes);
            },
        );
        ending.assert_reported(ended);
        assert!(path.exists(), "{ending:?} spent the record");
    }
}

/// Bound successors (#257) reuse this module's provisional-server harness.
#[path = "successor.rs"]
mod successor;
