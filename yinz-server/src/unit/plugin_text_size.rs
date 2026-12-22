//! A plugin's default text size through a real server, plugin process and client connections.
//!
//! The plugin is installed only in the user plugin directory and the default names it by an
//! alias, so both the directories and the identity come from the running plugin host.
use super::*;
use crate::native_update_tests::{Endpoints, Peer};
use std::{cell::RefCell, fs, rc::Rc, time::Instant};
use yinz_bus::thread_bus::native_update_test_observer::{observe, Registration, Sent};
use yinz_ipc::ipc::{ClientToServerMsg, IpcRecv, PixelDimensions};
use yinz_terminal::panes::grid::Grid;
use yinz_test_support::Watched;
use yinz_types::{
    data::LayoutInfo,
    mouse::MouseEvent,
    pane_size::{Size, SizeInPixels},
    position::Position,
    render_negotiation::{self as caps, Decision, Offer, Request},
    session_update::Command,
    structured_render::{
        decode, GeometryRecord, PaneGrid, PaneGrids, PaneMetrics, PaneMouse, PaneRect,
        PaneTextSize, WireCell,
    },
};

const WAIT: Duration = Duration::from_secs(45);
const SIZE: Size = Size { cols: 80, rows: 24 };
const NORMAL: (u16, u16) = (8, 20);
const COMPACT: (u16, u16) = (6, 16);

/// The rows the plugin draws for `client` at `size`, in columns and rows.
fn drawn((cols, rows): (u16, u16), client: ClientId, hit: &str) -> Vec<String> {
    (0..rows)
        .map(|row| {
            let text = format!("{row:02} {cols}x{rows} client {} hit {hit} ", client.get());
            let fill = "abcdefghij".chars().cycle();
            text.chars().chain(fill).take(cols.into()).collect()
        })
        .collect()
}

struct Session {
    server: thread::JoinHandle<()>,
    cleanup: Endpoints,
    senders: ThreadSenders,
    /// Clients whose departure has been sent to Screen.
    departed: Watched<Vec<ClientId>>,
    _tap: Registration,
    endpoint: PathBuf,
    _root: tempfile::TempDir,
}

impl Session {
    /// A session with the plugin in its only pane, and the native window that started it.
    fn start(shared: bool) -> (Self, Native) {
        let dir = tempfile::Builder::new().prefix("y925-").tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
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
        let plugin = root.join("plugins/sizes");
        fs::create_dir_all(&plugin).unwrap();
        fs::write(
            plugin.join("plugin.kdl"),
            "runner \"exec\"\ncommand \"./peer\"\npane\npermissions \"ReadApplicationState\"\n",
        )
        .unwrap();
        fs::write(plugin.join("peer.py"), include_str!("text_size_peer.py")).unwrap();
        yinz_test_support::write_warm_script(
            &plugin.join("peer"),
            "#!/bin/sh\nexec python3 -I -B \"$0.py\"\n",
        );
        let config = root.join("config.kdl");
        fs::write(
            &config,
            format!(
                "load_plugins clear-defaults=true
                user_plugin_dir {:?}
                plugins {{ panel location=\"file:sizes\" {{ shared {shared}; }}; }}
                plugin_text_sizes {{ panel \"compact\"; }}\n",
                root.join("plugins")
            ),
        )
        .unwrap();

        let endpoint = paths.socket_dir().join("main");
        let (tap, view) = channels::bounded(1);
        let server = {
            let (paths, endpoint) = (paths.clone(), endpoint.clone());
            thread::spawn(move || {
                let os = yinz_server_os::get_server_os_input().unwrap();
                run_server(paths, None, Box::new(os), endpoint, false, None, Some(tap))
            })
        };
        let cleanup = Endpoints(vec![endpoint.clone()]);
        let TestServerView {
            session, owners, ..
        } = view.recv_timeout(WAIT).unwrap();
        let mut native = Native::new(Peer::wait_for_listener(&endpoint), &owners);
        native.peer.send(ClientToServerMsg::FirstClientConnected {
            cli_assets: CliAssets {
                config_file_path: Some(config),
                data_dir: Some(paths.data_dir().to_owned()),
                cwd: Some(root),
                terminal_window_size: SIZE,
                layout: Some(LayoutInfo::Stringified(
                    "layout { pane { plugin location=\"panel\"; }; }".into(),
                )),
                ..Default::default()
            },
        });
        native.wait("a measured frame", |window| window.pane().is_some());

        let senders = session.read().unwrap().as_ref().unwrap().senders.clone();
        let departed = Watched::new(vec![]);
        let seen = departed.clone();
        let tap = observe(&senders, move |sent| {
            if let Sent::Screen(ScreenInstruction::RemoveClient(client)) = sent {
                seen.lock().push(*client);
            }
        })
        .unwrap();
        let session = Session {
            server,
            cleanup,
            senders,
            departed,
            _tap: tap,
            endpoint,
            _root: dir,
        };
        (session, native)
    }

    /// Close the window's connection, and return once Screen has handled its departure.
    fn detach(&self, native: Native) {
        let client = native.client;
        drop(native);
        self.departed
            .wait_until("the window's departure", WAIT, |departed| {
                departed.contains(&client).then_some(())
            });
        let (response_channel, answered) = channels::bounded(1);
        self.senders
            .send_to_screen(ScreenInstruction::ListNotifications { response_channel })
            .unwrap();
        answered.recv_timeout(WAIT).unwrap();
    }

    fn finish(self) {
        drop(self.cleanup);
        self.server.join().unwrap();
    }
}

/// A native window: the frame, and each pane's grid under it.
struct Native {
    peer: Peer,
    client: ClientId,
    reports: u64,
    cols: usize,
    cells: Vec<WireCell>,
    geometry: GeometryRecord,
    grids: Option<PaneGrids>,
}

impl Native {
    fn new(mut peer: Peer, owners: &envs::SessionState) -> Self {
        let identity = peer.request(&uuid::Uuid::new_v4().to_string(), Command::Identity);
        let id = u32::try_from(identity["requesting_client"].as_u64().unwrap()).unwrap();
        Native {
            peer,
            client: owners.resolve_client(ClientId::new(id)).unwrap(),
            reports: 0,
            cols: 0,
            cells: vec![],
            geometry: GeometryRecord { panes: vec![] },
            grids: None,
        }
    }

    /// Apply frames, and answer them as a window does, until `ready`.
    #[track_caller]
    fn wait(&mut self, what: &str, ready: impl Fn(&Self) -> bool) {
        let deadline = Instant::now() + WAIT;
        while !ready(self) {
            match self.peer.reader.recv_native_server_msg(Some(deadline)) {
                IpcRecv::Msg(ServerToClientMsg::Connected { .. }, _) => {
                    let mut offer = Offer::reader(None);
                    offer.features |= caps::PANE_GRIDS;
                    self.peer
                        .send(ClientToServerMsg::NativeRenderRequest(Request::Offer(
                            offer,
                        )));
                },
                IpcRecv::Msg(ServerToClientMsg::NativeRenderResult(decision), _) => {
                    assert!(matches!(decision, Decision::Selected(_)), "{decision:?}");
                },
                IpcRecv::Msg(ServerToClientMsg::RenderFrame { frame }, _) => self.apply(&frame),
                IpcRecv::Msg(ServerToClientMsg::Exit { exit_reason }, _) => {
                    panic!("the window was closed: {exit_reason:?}")
                },
                IpcRecv::Msg(..) => {},
                _ => panic!("the window never showed {what}: {:#?}", self.shown()),
            }
        }
    }

    fn apply(&mut self, bytes: &[u8]) {
        let frame = decode(bytes).unwrap();
        let header = *frame.header();
        self.peer
            .send(ClientToServerMsg::RenderFrameAck { seq: header.seq });
        let (cols, rows) = (usize::from(header.cols), usize::from(header.rows));
        if header.full_repaint() || header.clear() {
            self.cols = cols;
            self.cells = vec![WireCell::BLANK; cols * rows];
        }
        frame.apply(&mut self.cells, cols, rows);
        if let Some(geometry) = frame.geometry() {
            self.geometry = geometry;
        }
        let Some(mut grids) = frame.pane_grids else {
            return;
        };
        for pane in &mut grids.panes {
            if pane.has_grid() && pane.cells.is_empty() {
                let kept = self.grids.iter().flat_map(|grids| &grids.panes);
                let kept = kept.into_iter().find(|old| old.same_binding(pane)).unwrap();
                pane.cells.clone_from(&kept.cells);
                pane.clusters.clone_from(&kept.clusters);
            }
        }
        let metrics = grids.metrics;
        self.grids = Some(grids);
        // A layout change retires the epoch that a report names.
        if metrics.revision != 0 {
            return;
        }
        self.reports += 1;
        self.peer.send(ClientToServerMsg::TerminalPixelDimensions {
            pixel_dimensions: PixelDimensions {
                character_cell_size: Some(SizeInPixels {
                    width: NORMAL.0.into(),
                    height: NORMAL.1.into(),
                }),
                ..Default::default()
            },
        });
        self.peer.send(ClientToServerMsg::PaneMetrics(PaneMetrics {
            epoch: metrics.epoch,
            revision: self.reports,
            normal: NORMAL,
            compact: COMPACT,
        }));
    }

    /// The plugin's pane, once the server has accepted this window's cells.
    fn pane(&self) -> Option<(PaneRect, &PaneGrid)> {
        let grids = self
            .grids
            .as_ref()
            .filter(|grids| grids.metrics.revision != 0)?;
        let mut panes = self.geometry.panes.iter().zip(&grids.panes);
        let (rect, grid) = panes.find(|(rect, _)| !rect.popup())?;
        Some((rect.below_header(grid.header)?, grid))
    }

    /// Columns and rows of the pane in the frame.
    fn normal_size(&self) -> (u16, u16) {
        let (rect, _) = self.pane().unwrap();
        (rect.content_cols(), rect.content_rows())
    }

    fn compact_size(&self) -> (u16, u16) {
        let (cols, rows) = self.normal_size();
        (cols * NORMAL.0 / COMPACT.0, rows * NORMAL.1 / COMPACT.1)
    }

    /// The pane's rows as the window shows them: its own grid, or the frame without one.
    fn shown(&self) -> Vec<String> {
        let Some((rect, grid)) = self.pane() else {
            return vec![];
        };
        if grid.has_grid() {
            let rows = grid.cells.chunks(grid.size.0.into());
            return rows
                .map(|row| row.iter().map(|cell| cell.text(&grid.clusters)).collect())
                .collect();
        }
        let left = usize::from(rect.content_x());
        (rect.content_y()..rect.content_y() + rect.content_rows())
            .map(|y| {
                let start = usize::from(y) * self.cols + left;
                let row = &self.cells[start..start + usize::from(rect.content_cols())];
                row.iter().map(WireCell::character).collect()
            })
            .collect()
    }

    /// Press and release over a cell of the pane's compact grid.
    fn click(&mut self, (col, row): (u16, u16)) {
        let (rect, grid) = self.pane().unwrap();
        // The middle of the cell.
        let x = col * COMPACT.0 + COMPACT.0 / 2;
        let y = row * COMPACT.1 + COMPACT.1 / 2;
        let line = rect.content_y() + y / NORMAL.1;
        let position = Position::new(line.into(), rect.content_x() + x / NORMAL.0);
        let metrics = self.grids.as_ref().unwrap().metrics;
        let pointer = PaneMouse {
            epoch: metrics.epoch,
            revision: metrics.revision,
            token: grid.token,
            dx: x % NORMAL.0,
            dy: y % NORMAL.1,
            event: MouseEvent::new_left_press_event(position),
        };
        self.peer.send(ClientToServerMsg::PaneMouse(pointer));
        self.peer.send(ClientToServerMsg::PaneMouse(PaneMouse {
            event: MouseEvent::new_left_release_event(position),
            ..pointer
        }));
    }
}

fn blank_grid(size: Size) -> Grid {
    Grid::new(
        size.rows,
        size.cols,
        Rc::new(RefCell::new(Default::default())),
        Rc::new(RefCell::new(HashMap::new())),
        Rc::new(RefCell::new(
            yinz_terminal::panes::link_handler::LinkHandler::new(),
        )),
        Rc::new(RefCell::new(None)),
        Rc::new(RefCell::new(Default::default())),
        Rc::new(RefCell::new(Default::default())),
        Default::default(),
        false,
        true,
        true,
        true,
        false,
    )
}

/// An ANSI terminal, attached or watching.
struct Terminal {
    peer: Peer,
    grid: Grid,
}

impl Terminal {
    fn attach(session: &Session) -> Self {
        let mut peer = Peer::wait_for_listener(&session.endpoint);
        peer.send(ClientToServerMsg::AttachClient {
            cli_assets: CliAssets {
                terminal_window_size: SIZE,
                ..Default::default()
            },
            tab_number_to_focus: None,
            pane_to_focus: None,
        });
        Terminal {
            peer,
            grid: blank_grid(SIZE),
        }
    }

    fn watch(session: &Session) -> Self {
        let mut peer = Peer::wait_for_listener(&session.endpoint);
        peer.send(ClientToServerMsg::AttachWatcherClient {
            terminal_size: SIZE,
        });
        Terminal {
            peer,
            grid: blank_grid(SIZE),
        }
    }

    /// Resizing makes the server send a whole frame, so nothing shown before is needed.
    fn resize(&mut self, size: Size) {
        self.grid = blank_grid(size);
        self.peer
            .send(ClientToServerMsg::TerminalResize { new_size: size });
    }

    fn rows(&self) -> Vec<String> {
        let rows = self.grid.as_character_lines();
        rows.iter()
            .map(|row| row.iter().map(|cell| cell.character).collect())
            .collect()
    }

    /// Whether these rows are on screen in order, one under the other and at one column.
    fn shows(&self, pane: &[String]) -> bool {
        let rows = self.rows();
        rows.windows(pane.len()).any(|rows| {
            let at = rows[0].find(pane[0].as_str());
            at.is_some()
                && rows
                    .iter()
                    .zip(pane)
                    .all(|(row, wanted)| row.find(wanted.as_str()) == at)
        })
    }

    #[track_caller]
    fn wait_for_any(&mut self, panes: &[Vec<String>]) {
        let deadline = Instant::now() + WAIT;
        while !panes.iter().any(|pane| self.shows(pane)) {
            match self.peer.reader.recv_server_msg_until(deadline) {
                IpcRecv::Msg(ServerToClientMsg::Render { content }, _) => {
                    vte::Parser::new().advance(&mut self.grid, content.as_bytes());
                },
                IpcRecv::Msg(ServerToClientMsg::Exit { exit_reason }, _) => {
                    panic!("the terminal was closed: {exit_reason:?}")
                },
                IpcRecv::Msg(..) => {},
                _ => panic!(
                    "the terminal never showed the pane whole:\n{}\nwanted one of {panes:#?}",
                    self.rows().join("\n")
                ),
            }
        }
    }
}

#[test]
fn plugin_text_size_default_gives_each_viewer_of_a_shared_plugin_its_own_grid() {
    let (session, mut native) = Session::start(true);
    let client = native.client;
    native.wait("compact text", |window| {
        window.pane().is_some_and(|(_, grid)| grid.compact)
            && window.shown() == drawn(window.compact_size(), client, "none")
    });
    let normal = native.normal_size();
    let compact = native.compact_size();
    assert!(compact.0 > normal.0 && compact.1 > normal.1);

    let mut terminal = Terminal::attach(&session);
    let other = {
        let identity = terminal
            .peer
            .request(&uuid::Uuid::new_v4().to_string(), Command::Identity);
        ClientId::new(u32::try_from(identity["requesting_client"].as_u64().unwrap()).unwrap())
    };
    terminal.wait_for_any(&[drawn(normal, other, "none")]);

    // Past the last column and row that the terminal has, and past its layout, drawn last.
    let cell = (compact.0 - 1, compact.1 - 1);
    let hit = format!("{},{}", cell.0, cell.1);
    native.click(cell);
    native.wait("the click", |window| {
        window.shown() == drawn(compact, client, &hit)
    });
    terminal.wait_for_any(&[drawn(normal, other, &hit)]);

    for (choice, size) in [
        (PaneTextSize::Normal, normal),
        (PaneTextSize::Reset, compact),
    ] {
        native.peer.send(ClientToServerMsg::PaneTextSize(choice));
        native.wait("the chosen size", |window| {
            window.pane().is_some() && window.shown() == drawn(size, client, &hit)
        });
        assert!(terminal.shows(&drawn(normal, other, &hit)));
    }

    session.detach(native);
    assert!(terminal.shows(&drawn(normal, other, &hit)));
    terminal.resize(Size {
        cols: SIZE.cols + 3,
        rows: SIZE.rows + 2,
    });
    terminal.wait_for_any(&[drawn((normal.0 + 3, normal.1 + 2), other, &hit)]);
    session.finish();
}

/// The plugin's instance leaves with the window, so nothing draws the pane again for the watcher.
#[test]
fn plugin_text_size_of_a_departed_window_leaves_its_watchers_a_whole_pane() {
    let (session, mut native) = Session::start(false);
    let client = native.client;
    native.wait("compact text", |window| {
        window.pane().is_some_and(|(_, grid)| grid.compact)
            && window.shown() == drawn(window.compact_size(), client, "none")
    });
    let normal = native.normal_size();
    // Watchers see the top left of the window's grid.
    let mut visible = drawn(native.compact_size(), client, "none");
    visible.truncate(normal.1.into());
    for row in &mut visible {
        row.truncate(normal.0.into());
    }
    session
        .senders
        .send_to_screen(ScreenInstruction::SetFollowedClient(client))
        .unwrap();
    let mut watcher = Terminal::watch(&session);
    watcher.wait_for_any(std::slice::from_ref(&visible));

    session.detach(native);
    watcher.resize(Size {
        cols: SIZE.cols + 10,
        rows: SIZE.rows + 6,
    });
    // The host may draw the pane once at its normal size before it removes the instance.
    watcher.wait_for_any(&[visible, drawn(normal, client, "none")]);
    session.finish();
}
