//! A compact shell's size as the kernel holds it, through a real server, pty and process.
use super::*;
use crate::native_update_tests::{Endpoints, Peer};
use std::{fs, os::fd::AsRawFd, time::Instant};
use yinz_ipc::ipc::{ClientToServerMsg, IpcRecv, PixelDimensions};
use yinz_test_support::Watched;
use yinz_types::{
    data::LayoutInfo,
    internal_ids::TerminalId,
    pane_id::PaneId,
    pane_size::{Size, SizeInPixels},
    render_negotiation::{self as caps, Decision, Offer, Request},
    session_update::Command,
    structured_render::{decode, PaneMetrics},
};

const WAIT: Duration = Duration::from_secs(45);
const NORMAL: (u16, u16) = (8, 20);
const COMPACT: (u16, u16) = (6, 16);

/// Offers pane grids and reports both cells, as a window does, until a frame echoes a report.
/// A layout change retires the epoch a report names, so each new frame gets a fresh report.
fn measure(peer: &mut Peer) {
    let deadline = Instant::now() + WAIT;
    let mut revision = 0;
    loop {
        match peer.reader.recv_native_server_msg(Some(deadline)) {
            IpcRecv::Msg(ServerToClientMsg::Connected { .. }, _) => {
                let mut offer = Offer::reader(None);
                offer.features |= caps::PANE_GRIDS;
                peer.send(ClientToServerMsg::NativeRenderRequest(Request::Offer(
                    offer,
                )));
            },
            IpcRecv::Msg(ServerToClientMsg::NativeRenderResult(decision), _) => {
                assert!(matches!(decision, Decision::Selected(_)), "{decision:?}");
            },
            IpcRecv::Msg(ServerToClientMsg::RenderFrame { frame }, _) => {
                let frame = decode(&frame).unwrap();
                peer.send(ClientToServerMsg::RenderFrameAck {
                    seq: frame.header().seq,
                });
                let Some(grids) = frame.pane_grids else {
                    continue;
                };
                if grids.metrics.revision != 0 {
                    return;
                }
                revision += 1;
                peer.send(ClientToServerMsg::TerminalPixelDimensions {
                    pixel_dimensions: PixelDimensions {
                        character_cell_size: Some(SizeInPixels {
                            width: NORMAL.0.into(),
                            height: NORMAL.1.into(),
                        }),
                        ..Default::default()
                    },
                });
                peer.send(ClientToServerMsg::PaneMetrics(PaneMetrics {
                    epoch: grids.metrics.epoch,
                    revision,
                    normal: NORMAL,
                    compact: COMPACT,
                }));
            },
            IpcRecv::Msg(ServerToClientMsg::Exit { exit_reason }, _) => {
                panic!("attachment refused: {exit_reason:?}")
            },
            IpcRecv::Msg(..) => {},
            _ => panic!("the attachment's measurements were not accepted"),
        }
    }
}

#[test]
fn shell_density_reaches_the_kernel_window_size_and_is_restored() {
    let root = tempfile::Builder::new().prefix("y922-").tempdir().unwrap();
    let root = root.path().canonicalize().unwrap();
    let paths =
        Arc::new(RuntimePaths::resolve(&yinz_runtime::PathInputs::for_root(&root)).unwrap());
    for path in [
        paths.socket_dir(),
        paths.data_dir(),
        root.join("home").as_path(),
        root.join("tmp").as_path(),
    ] {
        yinz_runtime::shared::ensure_secure_dir(path).unwrap();
    }
    yinz_runtime::builtin_generation::install(paths.data_dir()).unwrap();
    let endpoint = paths.socket_dir().join("main");
    let script = root.join("pane");
    yinz_test_support::write_warm_script(
        &script,
        "#!/bin/sh\necho \"$YINZ_PANE_ID $(tty)\" > \"$0.tty\"\nwhile read -r line; do :; done\n",
    );
    // The shell can start after the last resize, so its report has to wake the test itself.
    let started = Watched::new(None::<String>);
    let report = root.join("pane.tty");
    nix::unistd::mkfifo(&report, nix::sys::stat::Mode::S_IRWXU).unwrap();
    {
        let started = started.clone();
        thread::spawn(move || *started.lock() = Some(fs::read_to_string(report).unwrap()));
    }
    let config = root.join("config.kdl");
    // Without a supervisor the shell is this process's own child, on the same kernel pty calls.
    fs::write(
        &config,
        "load_plugins clear-defaults=true\ndetachable_panes false\n",
    )
    .unwrap();

    let resizes = Watched::new(0usize);
    let (tap, view) = channels::bounded(1);
    let server = {
        let (paths, endpoint, resizes) = (paths.clone(), endpoint.clone(), resizes.clone());
        thread::spawn(move || {
            let os = yinz_server_os::get_server_os_input().unwrap();
            assert!(os.observe_pty_resizes(move || *resizes.lock() += 1));
            run_server(paths, None, Box::new(os), endpoint, false, None, Some(tap))
        })
    };
    let cleanup = Endpoints(vec![endpoint.clone()]);
    let TestServerView {
        session, owners, ..
    } = view.recv_timeout(WAIT).unwrap();
    let mut peer = Peer::wait_for_listener(&endpoint);
    let identity = peer.request(&uuid::Uuid::new_v4().to_string(), Command::Identity);
    // Screen admits reports from this attachment only, not from any holder of its number.
    let client_id = owners
        .resolve_client(ClientId::new(
            u32::try_from(identity["requesting_client"].as_u64().unwrap()).unwrap(),
        ))
        .unwrap();
    peer.send(ClientToServerMsg::FirstClientConnected {
        cli_assets: CliAssets {
            config_file_path: Some(config),
            data_dir: Some(paths.data_dir().to_owned()),
            cwd: Some(root.clone()),
            terminal_window_size: Size { cols: 80, rows: 24 },
            layout: Some(LayoutInfo::Stringified(format!(
                "layout {{ pane command=\"{}\"; }}",
                script.display()
            ))),
            ..Default::default()
        },
    });
    measure(&mut peer);

    let started = started.wait_until("the shell to name its terminal", WAIT, Clone::clone);
    let (id, tty) = started.trim().split_once(' ').unwrap();
    let pane_id = PaneId::Terminal(TerminalId::new(id.parse().unwrap()));
    let tty = fs::File::open(tty).unwrap();
    let window = || {
        let mut size = libc::winsize {
            ws_row: 0,
            ws_col: 0,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        // SAFETY: the descriptor is an open terminal and the ioctl writes one winsize.
        assert_eq!(
            unsafe { libc::ioctl(tty.as_raw_fd(), libc::TIOCGWINSZ, &mut size) },
            0
        );
        (size.ws_col, size.ws_row, size.ws_xpixel, size.ws_ypixel)
    };
    let in_cells =
        |(cols, rows): (u16, u16), cell: (u16, u16)| (cols, rows, cols * cell.0, rows * cell.1);
    // The observer fires after each resize call returns, so the kernel's size is read again then.
    let normal = resizes.wait_until("the ordinary pixel size", WAIT, |_| {
        let (cols, rows, ..) = window();
        (window() == in_cells((cols, rows), NORMAL)).then_some((cols, rows))
    });
    let compact = (
        normal.0 * NORMAL.0 / COMPACT.0,
        normal.1 * NORMAL.1 / COMPACT.1,
    );
    assert_ne!(normal, compact);

    let senders = session.read().unwrap().as_ref().unwrap().senders.clone();
    for (on, expected) in [
        (true, in_cells(compact, COMPACT)),
        (false, in_cells(normal, NORMAL)),
    ] {
        senders
            .send_to_screen(ScreenInstruction::SetPaneCompact {
                client_id,
                pane_id,
                compact: on,
            })
            .unwrap();
        resizes.wait_until_described(
            "the shell's kernel window size",
            WAIT,
            |_| (window() == expected).then_some(()),
            |count| format!("{:?}, wanted {expected:?}, {count} resizes", window()),
        );
    }
    drop(cleanup);
    server.join().unwrap();
}
