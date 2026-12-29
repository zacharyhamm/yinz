//! A plugin's default text size through a real server, plugin process and client connections.
//!
//! The plugin is installed only in the user plugin directory and the default names it by an
//! alias, so both the directories and the identity come from the running plugin host.
//!
//! `mixed_clients` uses the same session with a shell beside the plugin.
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

#[path = "mixed_clients.rs"]
mod mixed_clients;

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

/// An empty directory for a session, whose checkpoints are synced, and the files its layout names.
fn session_dir() -> yinz_test_support::SyncedFixture {
    yinz_test_support::SyncedFixture::with_prefix("y925-").unwrap()
}

struct Session {
    server: thread::JoinHandle<()>,
    cleanup: Endpoints,
    owners: envs::SessionState,
    /// Counts the resize calls made on any pane's pty.
    resizes: Watched<usize>,
    senders: ThreadSenders,
    /// Clients whose departure has been sent to Screen.
    departed: Watched<Vec<ClientId>>,
    _tap: Registration,
    endpoint: PathBuf,
    _root: yinz_test_support::SyncedFixture,
}

impl Session {
    /// A session with the plugin in its only pane, compact by default, and the native window
    /// that started it.
    fn with_plugin_pane(shared: bool) -> (Self, Native) {
        Self::start(
            session_dir(),
            "layout { pane { plugin location=\"panel\"; }; }",
            shared,
            "plugin_text_sizes { panel \"compact\"; }",
        )
    }

    /// A session in `dir` whose layout can name the plugin as `panel`, and the native window
    /// that started it.
    fn start(
        dir: yinz_test_support::SyncedFixture,
        layout: &str,
        shared: bool,
        settings: &str,
    ) -> (Self, Native) {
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
                {settings}\n",
                root.join("plugins")
            ),
        )
        .unwrap();

        let endpoint = paths.socket_dir().join("main");
        let resizes = Watched::new(0);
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
        let mut native = Native::connect(&endpoint, &owners, true);
        native.peer.send(ClientToServerMsg::FirstClientConnected {
            cli_assets: CliAssets {
                config_file_path: Some(config),
                data_dir: Some(paths.data_dir().to_owned()),
                cwd: Some(root),
                terminal_window_size: SIZE,
                layout: Some(LayoutInfo::Stringified(layout.into())),
                ..Default::default()
            },
        });
        native.wait("a measured frame", |window| window.pane(0).is_some());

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
            owners,
            resizes,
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

/// Attach to a session that is running already.
fn attach_message() -> ClientToServerMsg {
    ClientToServerMsg::AttachClient {
        cli_assets: CliAssets {
            terminal_window_size: SIZE,
            ..Default::default()
        },
        tab_number_to_focus: None,
        pane_to_focus: None,
    }
}

/// The id of a connection that has not attached yet, so that no output is skipped.
fn identify(peer: &mut Peer) -> ClientId {
    let identity = peer.request(&uuid::Uuid::new_v4().to_string(), Command::Identity);
    let id = identity["requesting_client"].as_u64().unwrap();
    ClientId::new(u32::try_from(id).unwrap())
}

/// The characters of `rect`'s content in a screen `cols` wide.
fn content(rect: &PaneRect, cols: usize, character: impl Fn(usize) -> char) -> Vec<String> {
    let left = usize::from(rect.content_x());
    (rect.content_y()..rect.content_y() + rect.content_rows())
        .map(|y| {
            let start = usize::from(y) * cols + left;
            let row = start..start + usize::from(rect.content_cols());
            row.map(&character).collect()
        })
        .collect()
}

/// A native window: the frame, and each pane's grid under it.
struct Native {
    /// A window from before pane grids does not offer them.
    offers_grids: bool,
    /// Whether it asks for acknowledgements of its input, which today's window does not.
    offers_input_acks: bool,
    offers_navigation: bool,
    navigation: Option<yinz_types::structured_render::Navigation>,
    /// The inputs it sent with `input`, and the newest count it was told.
    inputs: u64,
    input_ack: u64,
    peer: Peer,
    client: ClientId,
    reports: u64,
    cols: usize,
    cells: Vec<WireCell>,
    geometry: GeometryRecord,
    grids: Option<PaneGrids>,
}

impl Native {
    fn connect(endpoint: &Path, owners: &envs::SessionState, offers_grids: bool) -> Self {
        let mut peer = Peer::wait_for_listener(endpoint);
        let id = identify(&mut peer);
        Native {
            offers_grids,
            offers_input_acks: false,
            offers_navigation: false,
            navigation: None,
            inputs: 0,
            input_ack: 0,
            peer,
            client: owners.resolve_client(id).unwrap(),
            reports: 0,
            cols: 0,
            cells: vec![],
            geometry: GeometryRecord { panes: vec![] },
            grids: None,
        }
    }

    /// A window that asks for acknowledgements of its input.
    fn attach_acknowledged(session: &Session) -> Self {
        let mut native = Self::attach(session, true);
        native.offers_input_acks = true;
        native
    }

    fn input(&mut self, message: ClientToServerMsg) {
        assert!(message.is_counted_input());
        self.inputs += 1;
        self.peer.send(message);
    }

    fn attach(session: &Session, offers_grids: bool) -> Self {
        let mut native = Self::connect(&session.endpoint, &session.owners, offers_grids);
        native.peer.send(attach_message());
        native
    }

    #[track_caller]
    fn wait(&mut self, what: &str, ready: impl Fn(&Self) -> bool) {
        self.wait_checking(what, |_| {}, ready);
    }

    /// Apply frames, and answer them as a window does, until `ready`. `check` sees the window
    /// after each frame, so a wrong frame cannot hide behind the one that corrects it.
    #[track_caller]
    fn wait_checking(&mut self, what: &str, check: impl Fn(&Self), ready: impl Fn(&Self) -> bool) {
        let deadline = Instant::now() + WAIT;
        while !ready(self) {
            match self.peer.reader.recv_native_server_msg(Some(deadline)) {
                IpcRecv::Msg(ServerToClientMsg::Connected { .. }, _) => {
                    let mut offer = Offer::reader(None);
                    if self.offers_grids {
                        offer.features |= caps::PANE_GRIDS;
                    }
                    if self.offers_navigation {
                        offer.features |= caps::NAVIGATION;
                    }
                    if self.offers_input_acks {
                        offer.features |= caps::INPUT_ACKS;
                    }
                    self.peer
                        .send(ClientToServerMsg::NativeRenderRequest(Request::Offer(
                            offer,
                        )));
                },
                IpcRecv::Msg(ServerToClientMsg::NativeRenderResult(decision), _) => {
                    assert!(matches!(decision, Decision::Selected(_)), "{decision:?}");
                },
                IpcRecv::Msg(ServerToClientMsg::RenderFrame { frame }, _) => {
                    self.apply(&frame);
                    check(self);
                },
                IpcRecv::Msg(ServerToClientMsg::Exit { exit_reason }, _) => {
                    panic!("the window was closed: {exit_reason:?}")
                },
                IpcRecv::Msg(..) => {},
                _ => {
                    let shown: Vec<_> = (0..self.rects().len()).map(|n| self.shown(n)).collect();
                    panic!("the window never showed {what}: {shown:#?}")
                },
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
        if let Some(count) = frame.input_ack {
            assert!(
                self.offers_input_acks,
                "an acknowledgement nobody asked for"
            );
            assert!(self.input_ack < count && count <= self.inputs, "{count}");
            self.input_ack = count;
        }
        assert!(self.offers_navigation || frame.navigation.is_none());
        self.navigation = frame.navigation;
        assert!(self.offers_grids || frame.pane_grids.is_none());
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
            scaled: yinz_types::structured_render::ScaledCells::compact(COMPACT),
        }));
    }

    /// Where each pane is, from left to right and top to bottom, and its index in the geometry.
    fn rects(&self) -> Vec<(usize, PaneRect)> {
        let panes = self.geometry.panes.iter().copied().enumerate();
        let mut panes: Vec<_> = panes.filter(|(_, rect)| !rect.popup()).collect();
        panes.sort_by_key(|(_, rect)| (rect.x, rect.y));
        panes
    }

    /// The `nth` pane of `rects`, once the server has accepted this window's cells. A window
    /// that has no pane grids has only the rectangle.
    fn pane(&self, nth: usize) -> Option<(PaneRect, Option<&PaneGrid>)> {
        let (index, rect) = *self.rects().get(nth)?;
        if !self.offers_grids {
            return Some((rect, None));
        }
        let grids = self
            .grids
            .as_ref()
            .filter(|grids| grids.metrics.revision != 0)?;
        let grid = &grids.panes[index];
        Some((rect.below_header(grid.header)?, Some(grid)))
    }

    /// The pane's own grid, if it has one.
    fn grid(&self, nth: usize) -> Option<&PaneGrid> {
        self.pane(nth)?.1.filter(|grid| grid.has_grid())
    }

    fn compact(&self, nth: usize) -> bool {
        self.grid(nth)
            .is_some_and(|grid| grid.scale == yinz_types::structured_render::TextScale::COMPACT)
    }

    fn focuses(&self, nth: usize) -> bool {
        self.pane(nth).is_some_and(|(rect, _)| rect.focused())
    }

    /// Columns and rows of the pane in the frame.
    fn normal_size(&self, nth: usize) -> (u16, u16) {
        let (rect, _) = self.pane(nth).unwrap();
        (rect.content_cols(), rect.content_rows())
    }

    fn compact_size(&self, nth: usize) -> (u16, u16) {
        let (cols, rows) = self.normal_size(nth);
        (cols * NORMAL.0 / COMPACT.0, rows * NORMAL.1 / COMPACT.1)
    }

    /// The pane's rows as the window shows them: its own grid, or the frame without one.
    fn shown(&self, nth: usize) -> Vec<String> {
        if let Some(grid) = self.grid(nth) {
            let rows = grid.cells.chunks(grid.size.0.into());
            return rows
                .map(|row| row.iter().map(|cell| cell.text(&grid.clusters)).collect())
                .collect();
        }
        let Some((rect, _)) = self.pane(nth) else {
            return vec![];
        };
        content(&rect, self.cols, |at| self.cells[at].character())
    }

    /// Press and release over a cell of the pane as the window shows it.
    fn click(&mut self, nth: usize, cell: (u16, u16)) {
        self.pointer(nth, cell, MouseEvent::new_left_press_event);
        self.pointer(nth, cell, MouseEvent::new_left_release_event);
    }

    /// Send a mouse event over a cell of the pane as the window shows it.
    fn pointer(
        &mut self,
        nth: usize,
        (col, row): (u16, u16),
        event: impl Fn(Position) -> MouseEvent,
    ) {
        let (rect, grid) = self.pane(nth).unwrap();
        let cell = if self.compact(nth) { COMPACT } else { NORMAL };
        // The middle of the cell.
        let x = col * cell.0 + cell.0 / 2;
        let y = row * cell.1 + cell.1 / 2;
        let line = rect.content_y() + y / NORMAL.1;
        let position = Position::new(line.into(), rect.content_x() + x / NORMAL.0);
        let metrics = self.grids.as_ref().unwrap().metrics;
        let pointer = PaneMouse {
            epoch: metrics.epoch,
            revision: metrics.revision,
            token: grid.unwrap().token,
            dx: x % NORMAL.0,
            dy: y % NORMAL.1,
            event: event(position),
        };
        self.peer.send(ClientToServerMsg::PaneMouse(pointer));
    }

    /// Focus another pane. Its program is not told of this click.
    #[track_caller]
    fn focus(&mut self, nth: usize) {
        assert!(!self.focuses(nth));
        self.click(nth, (0, 0));
        self.wait("the focus", |window| window.focuses(nth));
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
    client: ClientId,
    /// What the server has put on this terminal's clipboard.
    copied: Vec<String>,
    grid: Grid,
}

impl Terminal {
    fn attach(session: &Session) -> Self {
        Self::connect(session, attach_message())
    }

    fn watch(session: &Session) -> Self {
        let terminal_size = SIZE;
        Self::connect(
            session,
            ClientToServerMsg::AttachWatcherClient { terminal_size },
        )
    }

    fn connect(session: &Session, attach: ClientToServerMsg) -> Self {
        let mut peer = Peer::wait_for_listener(&session.endpoint);
        let client = identify(&mut peer);
        peer.send(attach);
        Terminal {
            peer,
            client,
            copied: vec![],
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
        self.wait(&format!("one of {panes:#?}"), |terminal| {
            panes.iter().any(|pane| terminal.shows(pane))
        });
    }

    #[track_caller]
    fn wait(&mut self, what: &str, ready: impl Fn(&Self) -> bool) {
        let deadline = Instant::now() + WAIT;
        while !ready(self) {
            match self.peer.reader.recv_server_msg_until(deadline) {
                IpcRecv::Msg(ServerToClientMsg::Render { content }, _) => {
                    vte::Parser::new().advance(&mut self.grid, content.as_bytes());
                },
                IpcRecv::Msg(ServerToClientMsg::ClipboardUpdate { content }, _) => {
                    self.copied.push(content);
                },
                IpcRecv::Msg(ServerToClientMsg::Exit { exit_reason }, _) => {
                    panic!("the terminal was closed: {exit_reason:?}")
                },
                IpcRecv::Msg(..) => {},
                _ => panic!(
                    "the terminal never showed {what}:\n{}",
                    self.rows().join("\n")
                ),
            }
        }
    }
}

#[test]
fn plugin_text_size_default_gives_each_viewer_of_a_shared_plugin_its_own_grid() {
    let (session, mut native) = Session::with_plugin_pane(true);
    let client = native.client;
    native.wait("compact text", |window| {
        window.compact(0) && window.shown(0) == drawn(window.compact_size(0), client, "none")
    });
    let normal = native.normal_size(0);
    let compact = native.compact_size(0);
    assert!(compact.0 > normal.0 && compact.1 > normal.1);

    let mut terminal = Terminal::attach(&session);
    let other = terminal.client;
    terminal.wait_for_any(&[drawn(normal, other, "none")]);

    // Past the last column and row that the terminal has, and past its layout, drawn last.
    let cell = (compact.0 - 1, compact.1 - 1);
    let hit = format!("{},{}", cell.0, cell.1);
    native.click(0, cell);
    native.wait("the click", |window| {
        window.shown(0) == drawn(compact, client, &hit)
    });
    terminal.wait_for_any(&[drawn(normal, other, &hit)]);

    for (choice, size) in [
        (PaneTextSize::Normal, normal),
        (PaneTextSize::Reset, compact),
    ] {
        native.peer.send(ClientToServerMsg::PaneTextSize(choice));
        native.wait("the chosen size", |window| {
            window.pane(0).is_some() && window.shown(0) == drawn(size, client, &hit)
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
    let (session, mut native) = Session::with_plugin_pane(false);
    let client = native.client;
    native.wait("compact text", |window| {
        window.compact(0) && window.shown(0) == drawn(window.compact_size(0), client, "none")
    });
    let normal = native.normal_size(0);
    // Watchers see the top left of the window's grid.
    let mut visible = drawn(native.compact_size(0), client, "none");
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

#[test]
fn navigation_metadata_reaches_the_window_from_the_bundled_tab_bar() {
    check_bar_navigation("yinz:tab-bar");
}

#[test]
fn navigation_metadata_reaches_the_window_from_the_bundled_compact_bar() {
    check_bar_navigation("yinz:compact-bar");
}

fn check_bar_navigation(location: &str) {
    use yinz_types::{
        keys::{BareKey, KeyWithModifier},
        structured_render::NavigationAction,
    };
    let (session, first) = Session::start(
        session_dir(),
        &r#"layout {
            default_tab_template {
                pane size=1 borderless=true { plugin location="yinz:tab-bar"; }
                children
            }
            tab name="same" { pane { plugin location="panel"; }; }
            tab name="same" { pane { plugin location="panel"; }; }
        }"#
        .replace("yinz:tab-bar", location),
        false,
        r#"show_startup_tips false
        default_mode "normal"
        keybinds clear-defaults=true { normal { bind "n" { GoToNextTab; }; }; }"#,
    );
    let mut window = Native::attach(&session, true);
    window.offers_navigation = true;
    let n = KeyWithModifier::new(BareKey::Char('n'));
    window.wait("the next tab and its shortcut", |window| {
        window.pane(0).is_some()
            && window.navigation.as_ref().is_some_and(|nav| {
                nav.order.len() == 2
                    && nav.shortcut(&n, b"n") == Some(NavigationAction::NextTab)
                    && nav.bars.iter().any(|(_, hits)| !hits.is_empty())
            })
    });
    let nav = window.navigation.as_ref().unwrap();
    let (token, hits) = nav.bars.iter().find(|(_, hits)| !hits.is_empty()).unwrap();
    assert_eq!(window.pane(0).unwrap().1.unwrap().token, *token);
    let hit = hits.first().unwrap();
    let target = hit.target.clone();
    assert_ne!(target, nav.active);
    window.click(
        0,
        (
            hit.columns.start.try_into().unwrap(),
            hit.row.try_into().unwrap(),
        ),
    );
    window.wait("the clicked incarnation", |window| {
        window
            .navigation
            .as_ref()
            .is_some_and(|nav| nav.active == target)
    });
    session.detach(window);
    session.detach(first);
    session.finish();
}
