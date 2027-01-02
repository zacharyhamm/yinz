//! The window's side of the apps in its panes. Here the app's side is made by hand, so a test
//! sees each packet. `yinz-display` tests both real sides.
use super::*;
use nix::{
    errno::Errno,
    fcntl::{fcntl, FcntlArg, SealFlag},
    sys::{
        memfd::{memfd_create, MFdFlags},
        socket::{
            bind, listen, recv, sendmsg, socket, AddressFamily, Backlog, ControlMessage, MsgFlags,
            SockFlag, SockType, UnixAddr,
        },
    },
};
use rustix::net::SocketFlags;
use std::{
    io::{IoSlice, Write},
    os::fd::{AsRawFd, OwnedFd},
};
use yinz_display::{Input, Modifiers, Unit, View};
use yinz_types::{
    app_pane::AppPaneId,
    internal_ids::TerminalId,
    render_negotiation as caps,
    structured_render::{
        AppPanePlace, AppPanes, FrameBuilder, GeometryRecord, PaneAssociation, PaneRect, WireCell,
        PANE_FLOATING, PANE_FOCUSED, PANE_POPUP, PANE_SELECTABLE,
    },
};

use crate::window::pane_apps::Source;

#[path = "app_keys.rs"]
mod app_keys;
#[path = "app_pointer.rs"]
mod app_pointer;
#[path = "app_shortcuts.rs"]
mod app_shortcuts;

pub(in crate::window::tests) const PANE: [u8; 12] = *b"012345abcdef";
pub(in crate::window::tests) const OTHER: [u8; 12] = *b"fedcba543210";

pub(super) type Panes<'a> = &'a [(Option<[u8; 12]>, PaneRect)];
/// Rectangles of cells, each as x, y, columns and rows.
type Parts<'a> = &'a [(u32, u32, u32, u32)];

/// What an app says to every window first. One of an older version, which takes no pointer.
pub(super) const GREETING: &[u8] = b"yinz-app\x01\0\0\0";
/// The same from an app that takes the pointer.
const POINTER_GREETING: &[u8] = b"yinz-app\x01\0\0\0\x01\0\0\0";

/// A pane of the 18 by 2 window with a border on its left and right.
pub(in crate::window::tests) fn pane(flags: u8) -> PaneRect {
    PaneRect {
        cols: 18,
        rows: 2,
        left: 1,
        right: 1,
        flags: PANE_SELECTABLE | flags,
        ..Default::default()
    }
}

/// A full frame of text with these panes. Those in `headers` have rows above their content.
pub(in crate::window::tests) fn frame(
    size: (u16, u16),
    seq: u64,
    panes: Panes<'_>,
    headers: &[u16],
) -> ServerToClientMsg {
    frame_with(size, seq, panes, headers, |_| {})
}

/// The same with what `add` puts into the frame.
fn frame_with(
    (cols, rows): (u16, u16),
    seq: u64,
    panes: Panes<'_>,
    headers: &[u16],
    add: impl FnOnce(&mut FrameBuilder),
) -> ServerToClientMsg {
    let mut frame = FrameBuilder::new(cols, rows, seq);
    frame.set_full_repaint(true);
    let text = WireCell {
        ch: 'M' as u32,
        ..WireCell::BLANK
    };
    for row in 0..rows {
        frame.push_row(row, 0, &vec![text; cols.into()]);
    }
    frame.push_geometry(&GeometryRecord {
        panes: panes.iter().map(|(_, pane)| *pane).collect(),
    });
    let associations: Vec<_> = (0..)
        .zip(panes)
        .filter_map(|(pane, (supervisor, _))| {
            Some(PaneAssociation {
                pane,
                terminal: TerminalId::new(4 + u32::from(pane)),
                supervisor: (*supervisor)?,
            })
        })
        .collect();
    if !associations.is_empty() {
        frame.push_pane_associations(&associations);
    }
    frame.push_pane_headers(headers);
    add(&mut frame);
    ServerToClientMsg::RenderFrame {
        frame: frame.finish(),
    }
}

/// Show an app in the window of `source`, whose session says that the client is in Locked mode.
pub(in crate::window::tests) fn show_locked_app(
    source: &mut super::super::remote_switch::Source,
) -> (Listener, Link) {
    let mut offer = caps::Offer::reader(None);
    offer.features |= caps::PANE_ASSOCIATIONS | caps::PANE_HEADERS | caps::LOCKED_MODE;
    let agreement = offer.select(None).unwrap();
    source.app.state.negotiate(agreement, None);
    let listener = Listener::new(&source.app);
    let panes = [(Some(PANE), pane(PANE_FOCUSED))];
    let frame = frame_with((18, 2), 10, &panes, &[], |frame| frame.push_locked(true));
    source.peer.send(frame);
    source.pump("the app's pane", |app| !app.visible_app_panes().is_empty());
    let ack = source.peer.recv();
    assert_eq!(ack, ClientToServerMsg::RenderFrameAck { seq: 10 });
    source.app.follow_pane_apps();
    let (app, asked) = listener.asked();
    let Request::Show(view) = asked else {
        panic!("the window asked for {asked:?}");
    };
    app.draw((view.width, view.height), COLOR);
    source.pump("the app's picture", |app| !app.app_pictures().is_empty());
    (listener, app)
}

pub(super) struct Window {
    pub(super) app: App,
    pub(super) session: Peer,
    wakes: Receiver<u64>,
    /// In cells.
    size: (u16, u16),
    frames: u64,
    pub(super) agreement: caps::Agreement,
    /// What every frame says about the panes of apps.
    pub(super) answer: Option<AppPanes>,
    _root: yinz_test_support::SyncedFixture,
}

impl Window {
    pub(super) fn open() -> Self {
        Self::configure(|_| {})
    }

    fn configure(configure: impl FnOnce(&mut yinz_runtime::PathInputs)) -> Self {
        let root = yinz_test_support::SyncedFixture::new().unwrap();
        let mut inputs = yinz_runtime::PathInputs::for_root(root.path());
        configure(&mut inputs);
        let paths = yinz_runtime::RuntimePaths::resolve(&inputs).unwrap();
        fs::create_dir_all(paths.socket_dir()).unwrap();
        fs::create_dir_all(paths.tmp_dir()).unwrap();
        let mut app = switch_app(CliArgs::default());
        app.paths = Arc::new(paths);
        let (wake, wakes) = mpsc::channel();
        app.wake_reader = Arc::new(move |id| wake.send(id).is_ok());
        let (mut app, mut session) = super::open(app, Host::Embedding, session::Endpoint::Local);
        let agreement = negotiate_capture(&mut app, &mut session);
        app.connection_geometry.received_frame = false;
        Self {
            app,
            session,
            wakes,
            size: (18, 2),
            frames: 0,
            agreement,
            answer: None,
            _root: root,
        }
    }

    /// A window of 30 by 9 cells that shows these panes of a remote session. The second one is the
    /// placeholder for an app of this computer, which is connected and was asked for this view.
    fn with_placeholder(panes: Panes<'_>, greeting: &[u8]) -> (Self, Listener, Link, View) {
        let mut window = Self::open();
        window.size = (30, 9);
        window.app.endpoint = session::Endpoint::Forwarded(Some("host".into()));
        window.app.args.session_name = Some("main".into());
        let (_, listener) = Listener::recorded(&window.app, 1, Some("host"), "main");
        let place = AppPanePlace::Visible {
            pane: 1,
            terminal: TerminalId::new(5),
        };
        window.answer = Some(AppPanes {
            question: 0,
            apps: [(AppPaneId::new(1), place)].into(),
        });
        window.show(panes);
        let app = until("the app's connection", || {
            let link = listener.accept().ok()?;
            link.send(greeting, None).is_ok().then_some(link)
        });
        window.receive();
        window.app.follow_pane_apps();
        let Some(Request::Show(view)) = app.request() else {
            panic!("expected the pane's size");
        };
        (window, listener, app, view)
    }

    /// Show these panes, and run the end of an event loop's turn.
    pub(super) fn show(&mut self, panes: Panes<'_>) {
        self.show_with_headers(panes, &[]);
    }

    pub(super) fn show_with_headers(&mut self, panes: Panes<'_>, headers: &[u16]) {
        self.show_with(panes, headers, |_| {});
    }

    fn show_with(
        &mut self,
        panes: Panes<'_>,
        headers: &[u16],
        add: impl FnOnce(&mut FrameBuilder),
    ) {
        self.frames += 1;
        let answer = self.answer.as_ref();
        let frame = frame_with(self.size, self.frames, panes, headers, |frame| {
            if let Some(answer) = answer {
                frame.push_app_panes(answer);
            }
            add(frame);
        });
        self.session.message(&mut self.app, frame);
        self.app.follow_pane_apps();
    }

    /// A view of this many cells.
    pub(super) fn view(&self, cols: u32, rows: u32, focused: bool) -> View {
        let cell = self.app.cache.metrics();
        View {
            width: cols * cell.width,
            height: rows * cell.height,
            focused,
        }
    }

    /// Deliver what the app's thread sent.
    pub(super) fn receive(&mut self) {
        loop {
            let id = self.wakes.recv_timeout(Duration::from_secs(30)).unwrap();
            if id == APPS_WAKE {
                self.app
                    .dispatch_user_event(id, || panic!("the window exited"));
                return;
            }
        }
    }

    fn present(&mut self, splash: bool) {
        let now = Instant::now();
        self.app.pacer.drawn(now);
        self.app.frame_presented(now, splash, None).unwrap();
    }

    fn draws(&self) -> bool {
        self.app.pacer.decide(Instant::now()) != Decision::Idle
    }

    /// The sizes of the pictures in the next frame.
    pub(super) fn pictures(&self) -> Vec<(u32, u32)> {
        let pictures = self.app.app_pictures();
        pictures.iter().map(|picture| picture.size).collect()
    }

    /// Draw the current frame, as `App::paint` does.
    fn shoot(&mut self, renderer: &mut crate::render::renderer::Renderer) -> Shot {
        let app = &mut self.app;
        let cell = app.cache.metrics();
        let sides = app.padding_layout().margins;
        let size = (
            u32::from(self.size.0) * cell.width + sides.left + sides.right + 5,
            u32::from(self.size.1) * cell.height + sides.top + sides.bottom + 7,
        );
        let origin = app.content_origin(size);
        let refreshed = app.refresh_rows(Some(size)).unwrap().unwrap();
        let pass = app.pane_pass(&refreshed.panes, size, origin, None);
        renderer.draw_retained(
            &app.retained,
            app.cache.atlases(),
            size,
            Frame {
                origin,
                panes: pass.as_ref(),
                pictures: &app.app_pictures(),
                ..Default::default()
            },
        );
        Shot {
            pixels: crate::render::renderer::gpu_tests::read_target(renderer, size),
            size,
            origin,
            cell: (cell.width, cell.height),
        }
    }
}

/// What a window showed.
struct Shot {
    pixels: Vec<u8>,
    size: (u32, u32),
    origin: (i32, i32),
    cell: (u32, u32),
}

/// An app's colour. Each channel has another value, and nothing else here has this colour.
const COLOR: u32 = 0xff_10_78_dc;

impl Shot {
    /// The app's colour is in exactly these cells.
    #[track_caller]
    fn assert_app_in(&self, parts: Parts<'_>, what: &str) {
        for y in 0..self.size.1 {
            for x in 0..self.size.0 {
                let at = (((self.size.1 - 1 - y) * self.size.0 + x) * 4) as usize;
                let shown = self.pixels[at..at + 4] == [0x10, 0x78, 0xdc, 0xff];
                let cell = x
                    .checked_sub(self.origin.0 as u32)
                    .zip(y.checked_sub(self.origin.1 as u32))
                    .map(|(x, y)| (x / self.cell.0, y / self.cell.1));
                let expected = cell.is_some_and(|(col, row)| {
                    parts.iter().any(|(x, y, cols, rows)| {
                        (*x..x + cols).contains(&col) && (*y..y + rows).contains(&row)
                    })
                });
                assert_eq!(shown, expected, "{what}: pixel ({x}, {y}), cell {cell:?}");
            }
        }
    }
}

/// The socket of an app.
pub(in crate::window::tests) struct Listener(OwnedFd);

/// The app's end of one connection.
#[derive(Debug)]
pub(in crate::window::tests) struct Link(OwnedFd);

#[derive(Debug, PartialEq)]
pub(in crate::window::tests) enum Request {
    Show(View),
    Hide,
    Presented,
    Take,
    Opened,
    Close,
    Input(Input),
    /// As its name, with every modifier.
    Key(String),
}

fn retry<T>(what: &str, mut call: impl FnMut() -> nix::Result<T>) -> T {
    until(what, || match call() {
        Ok(result) => Some(result),
        Err(Errno::EAGAIN) => None,
        Err(error) => panic!("{what}: {error}"),
    })
}

impl Listener {
    pub(in crate::window::tests) fn new(app: &App) -> Self {
        Self::named(app, str::from_utf8(&PANE).unwrap())
    }

    /// The socket with this name, which is that of a pane or of an app.
    pub(super) fn named(app: &App, name: &str) -> Self {
        let directory = app.paths.app_socket_dir();
        fs::create_dir_all(&directory).unwrap();
        let socket = socket(
            AddressFamily::Unix,
            SockType::SeqPacket,
            SockFlag::SOCK_NONBLOCK | SockFlag::SOCK_CLOEXEC,
            None,
        )
        .unwrap();
        bind(
            socket.as_raw_fd(),
            &UnixAddr::new(&directory.join(name)).unwrap(),
        )
        .unwrap();
        listen(&socket, Backlog::new(8).unwrap()).unwrap();
        Self(socket)
    }

    /// The socket of an app that runs outside any pane for this session, with its record. Returns the
    /// app's ID too.
    pub(super) fn recorded(
        app: &App,
        number: u8,
        host: Option<&str>,
        session: &str,
    ) -> (String, Self) {
        let name = format!("app-{number:016x}");
        let listener = Self::named(app, &name);
        let host = host.map_or("null".to_owned(), |host| format!("\"{host}\""));
        let record =
            format!(r#"{{"app":"{name}","program":"editor","host":{host},"session":"{session}"}}"#);
        let directory = app.paths.app_socket_dir();
        let unfinished = directory.join("record");
        fs::write(&unfinished, record).unwrap();
        fs::rename(unfinished, directory.join(format!("{name}.json"))).unwrap();
        (name, listener)
    }

    /// A connection that waits.
    pub(super) fn accept(&self) -> nix::Result<Link> {
        let flags = SocketFlags::NONBLOCK | SocketFlags::CLOEXEC;
        rustix::net::accept_with(&self.0, flags)
            .map(Link)
            .map_err(|error| Errno::from_raw(error.raw_os_error()))
    }

    /// The connection that asks for the app, and what it asks. A window first connects to every
    /// socket once, to see whether its app still runs.
    pub(in crate::window::tests) fn asked(&self) -> (Link, Request) {
        self.asked_after(GREETING)
    }

    fn asked_after(&self, greeting: &[u8]) -> (Link, Request) {
        loop {
            let link = retry("a connection", || self.accept());
            if link.send(greeting, None).is_ok()
                && let Some(request) = link.request()
            {
                return (link, request);
            }
        }
    }
}

impl Link {
    pub(super) fn send(&self, bytes: &[u8], memory: Option<&OwnedFd>) -> nix::Result<usize> {
        let memory = memory.map(|memory| [memory.as_raw_fd()]);
        let files: Vec<_> = memory
            .iter()
            .map(|memory| ControlMessage::ScmRights(memory))
            .collect();
        sendmsg::<()>(
            self.0.as_raw_fd(),
            &[IoSlice::new(bytes)],
            &files,
            MsgFlags::MSG_NOSIGNAL,
            None,
        )
    }

    /// Send a picture of this size in one colour.
    pub(in crate::window::tests) fn draw(&self, (width, height): (u32, u32), color: u32) {
        let flags = MFdFlags::MFD_ALLOW_SEALING | MFdFlags::MFD_CLOEXEC;
        let memory = memfd_create("test-app", flags).unwrap();
        let bytes = color.to_ne_bytes().repeat((width * height) as usize);
        fs::File::from(memory.try_clone().unwrap())
            .write_all(&bytes)
            .unwrap();
        fcntl(&memory, FcntlArg::F_ADD_SEALS(SealFlag::F_SEAL_SHRINK)).unwrap();
        let mut message = vec![1];
        for number in [width, height, 0] {
            message.extend(number.to_le_bytes());
        }
        self.send(&message, Some(&memory)).unwrap();
    }

    /// Say that there is nothing to show, as for an app that another window has.
    fn withdraw(&self) {
        let mut message = [0; 13];
        message[0] = 2;
        self.send(&message, None).unwrap();
    }

    /// The space that the window has for the app now.
    #[track_caller]
    fn asked_size(&self) -> (u32, u32) {
        match self.request() {
            Some(Request::Show(view)) => (view.width, view.height),
            other => panic!("expected the pane's size, got {other:?}"),
        }
    }

    /// The next request. None once the window is gone.
    pub(in crate::window::tests) fn request(&self) -> Option<Request> {
        retry("a request", || self.receive())
    }

    /// The request that waits. None once the window is gone.
    pub(super) fn receive(&self) -> nix::Result<Option<Request>> {
        let mut bytes = [0; 64];
        let length = recv(self.0.as_raw_fd(), &mut bytes, MsgFlags::empty())?;
        if length == 0 {
            return Ok(None);
        }
        assert_eq!(length, 13);
        let number = |at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
        Ok(Some(match bytes[0] {
            1 => Request::Show(View {
                width: number(1),
                height: number(5),
                focused: number(9) != 0,
            }),
            2 => Request::Hide,
            3 => Request::Presented,
            4 => Request::Take,
            5 => Request::Opened,
            6 => Request::Close,
            kind @ 7..=10 => Request::Input(input(kind, [number(1), number(5), number(9)])),
            11 => Request::Key(key(number(1), number(5))),
            kind => panic!("unknown request {kind}"),
        }))
    }
}

/// A key as the window sends it. Here are only those that the tests type.
fn key(number: u32, held: u32) -> String {
    use yinz_types::keys::{BareKey, KeyModifier::*, KeyWithModifier};
    let named = number.checked_sub(0x11_0000);
    let bare_key = match named {
        None => BareKey::Char(char::from_u32(number).unwrap()),
        Some(13) => BareKey::Enter,
        Some(named) => BareKey::F((named - 20).try_into().unwrap()),
    };
    let modifiers = [Shift, Ctrl, Alt, Super].into_iter().enumerate();
    let held = modifiers.filter(|(at, _)| held & 1 << at != 0);
    let modifiers = held.map(|(_, modifier)| modifier).collect();
    KeyWithModifier::new_with_modifiers(bare_key, modifiers).to_string()
}

/// What a window tells an app about the pointer.
fn input(kind: u8, [x, y, flags]: [u32; 3]) -> Input {
    let held = |at: u32| flags & 1 << at != 0;
    let modifiers = Modifiers {
        shift: held(0),
        ctrl: held(1),
        alt: held(2),
        logo: held(3),
    };
    let parts = |parts: u32, unit: f64| f64::from(parts.cast_signed()) / unit;
    match kind {
        7 => Input::Motion {
            x: parts(x, 256.0),
            y: parts(y, 256.0),
            modifiers,
        },
        8 => Input::Button {
            button: x,
            pressed: y != 0,
            modifiers,
        },
        9 => {
            let (unit, size) = if held(4) {
                (Unit::Lines, 120.0)
            } else {
                (Unit::Pixels, 256.0)
            };
            Input::Wheel {
                x: parts(x, size),
                y: parts(y, size),
                unit,
                ended: held(5),
                modifiers,
            }
        },
        _ => Input::Leave,
    }
}

#[test]
fn apps_are_looked_for_in_the_local_panes_on_screen() {
    let mut window = Window::open();
    assert!(window.app.visible_app_panes().is_empty(), "no frame yet");
    window.show(&[(Some(PANE), pane(PANE_FOCUSED)), (Some(OTHER), pane(0))]);
    let shown = [
        (Source::Pane(PANE), window.view(16, 2, true)),
        (Source::Pane(OTHER), window.view(16, 2, false)),
    ];
    assert_eq!(window.app.visible_app_panes(), shown);
    window.app.set_focused(false).unwrap();
    let behind = [
        (Source::Pane(PANE), window.view(16, 2, false)),
        (Source::Pane(OTHER), window.view(16, 2, false)),
    ];
    assert_eq!(window.app.visible_app_panes(), behind);
    window.app.set_focused(true).unwrap();

    // Another machine's panes, a capture, and a window that lost its session.
    window.app.endpoint = session::Endpoint::Forwarded(Some("host".into()));
    assert!(window.app.visible_app_panes().is_empty());
    window.app.endpoint = session::Endpoint::Local;
    for args in [
        TerminalArgs {
            headless: true,
            ..Default::default()
        },
        TerminalArgs {
            duration_secs: Some(5),
            ..Default::default()
        },
        TerminalArgs {
            record: Some("frames".into()),
            ..Default::default()
        },
    ] {
        let interactive = std::mem::replace(&mut window.app.args, args);
        assert!(window.app.visible_app_panes().is_empty());
        window.app.args = interactive;
    }
    assert_eq!(window.app.visible_app_panes(), shown);
    let sender = window.app.sender.take();
    assert!(window.app.visible_app_panes().is_empty());
    window.app.sender = sender;

    // A stacked pane has only its title, and the frame can name fewer panes than it has.
    let folded = PaneRect { top: 2, ..pane(0) };
    window.show(&[(Some(PANE), folded), (None, pane(PANE_FOCUSED))]);
    assert!(window.app.visible_app_panes().is_empty());
}

#[test]
fn a_remote_window_looks_for_no_app_in_its_panes() {
    let mut window = Window::open();
    // It does not even look for the apps of a session whose host it does not know.
    window.app.endpoint = session::Endpoint::Forwarded(None);
    window.show(&[(Some(PANE), pane(PANE_FOCUSED))]);
    assert!(!window.app.paths.app_socket_dir().exists());
    window.app.endpoint = session::Endpoint::Local;
    window.app.follow_pane_apps();
    until("the directory", || {
        window.app.paths.app_socket_dir().exists().then_some(())
    });
}

#[test]
fn an_app_draws_the_next_picture_after_the_window_drew() {
    let mut window = Window::open();
    let listener = Listener::new(&window.app);
    window.show(&[(Some(PANE), pane(PANE_FOCUSED))]);
    let (app, asked) = listener.asked();
    assert_eq!(asked, Request::Show(window.view(16, 2, true)));
    assert_eq!(app.request(), Some(Request::Take), "the user is here");

    window.present(false);
    assert!(!window.draws());
    app.draw((2, 1), COLOR);
    window.receive();
    assert!(window.draws(), "the app waits for a frame");
    // The splash hides the pane. Each later frame reports a picture once.
    window.present(true);
    window.app.set_focused(false).unwrap();
    window.app.follow_pane_apps();
    window.present(false);
    window.present(false);
    window.show(&[(Some(OTHER), pane(0))]);
    assert_eq!(
        app.request(),
        Some(Request::Show(window.view(16, 2, false)))
    );
    assert_eq!(app.request(), Some(Request::Presented));
    assert_eq!(app.request(), Some(Request::Hide));

    // A picture that came too late waits until the pane is back.
    window.present(false);
    app.draw((2, 1), COLOR);
    window.receive();
    assert!(!window.draws());
    window.present(false);
    window.show(&[(Some(PANE), pane(0))]);
    assert!(window.draws());
    window.present(false);
    assert_eq!(
        app.request(),
        Some(Request::Show(window.view(16, 2, false)))
    );
    assert_eq!(app.request(), Some(Request::Presented));

    // The user comes back to the window, which takes the app from any other one.
    window.app.set_focused(true).unwrap();
    window.app.follow_pane_apps();
    assert_eq!(app.request(), Some(Request::Take));
    window.app.set_focused(false).unwrap();
    window.app.follow_pane_apps();

    // The pane's text comes back without the app.
    drop(app);
    window.receive();
    window.app.set_focused(true).unwrap();
    window.app.follow_pane_apps();
    let (app, asked) = listener.asked();
    assert_eq!(asked, Request::Show(window.view(16, 2, false)));
    assert_eq!(app.request(), Some(Request::Take));

    // Nor does an error window show it.
    window
        .app
        .enter_startup_error(anyhow!("the session is gone"));
    window.app.follow_pane_apps();
    assert_eq!(app.request(), Some(Request::Hide));
    drop(window.app);
    assert_eq!(app.request(), None);
}

/// A pane of whole cells at this place, without a border.
fn area(x: u16, y: u16, cols: u16, rows: u16, flags: u8) -> PaneRect {
    PaneRect {
        x,
        y,
        cols,
        rows,
        flags: PANE_SELECTABLE | flags,
        ..Default::default()
    }
}

/// The same with a border around its content.
fn framed(x: u16, y: u16, cols: u16, rows: u16, flags: u8) -> PaneRect {
    PaneRect {
        top: 1,
        bottom: 1,
        left: 1,
        right: 1,
        ..area(x, y, cols, rows, flags)
    }
}

#[test]
fn an_app_fills_exactly_the_visible_part_of_its_pane() {
    // The panes in paint order, and the cells where the app is.
    let cases: [(&str, Panes<'_>, Parts<'_>); 8] = [
        (
            "a plain pane beside another",
            &[
                (Some(PANE), area(0, 0, 15, 8, PANE_FOCUSED)),
                (Some(OTHER), area(15, 0, 15, 8, 0)),
            ],
            &[(0, 0, 15, 8)],
        ),
        (
            "a split that moved the pane",
            &[
                (Some(OTHER), area(0, 0, 15, 8, 0)),
                (Some(PANE), area(15, 0, 15, 8, PANE_FOCUSED)),
            ],
            &[(15, 0, 15, 8)],
        ),
        (
            "a framed pane",
            &[(Some(PANE), framed(2, 0, 20, 7, PANE_FOCUSED))],
            &[(3, 1, 18, 5)],
        ),
        (
            "below a floating pane",
            &[
                (Some(PANE), area(0, 0, 30, 8, 0)),
                (Some(OTHER), framed(10, 2, 10, 3, PANE_FLOATING)),
            ],
            &[(0, 0, 30, 2), (0, 2, 10, 3), (20, 2, 10, 3), (0, 5, 30, 3)],
        ),
        (
            "below the command palette",
            &[
                (Some(PANE), framed(0, 0, 30, 8, PANE_FOCUSED)),
                (None, area(5, 0, 20, 4, PANE_POPUP)),
            ],
            &[(1, 1, 4, 3), (25, 1, 4, 3), (1, 4, 28, 3)],
        ),
        (
            "behind a pane that covers it",
            &[
                (Some(PANE), framed(0, 0, 30, 8, 0)),
                (Some(OTHER), area(0, 0, 30, 8, PANE_FLOATING)),
            ],
            &[],
        ),
        (
            "in the floating pane",
            &[
                (Some(OTHER), area(0, 0, 30, 8, 0)),
                (Some(PANE), framed(10, 2, 12, 5, PANE_FLOATING)),
            ],
            &[(11, 3, 10, 3)],
        ),
        (
            "a pane that fills the window",
            &[(Some(PANE), area(0, 0, 30, 8, PANE_FOCUSED))],
            &[(0, 0, 30, 8)],
        ),
    ];
    crate::render::renderer::gpu_tests::with_renderer(|renderer| {
        for (points, padding) in [(None, None), (Some(18.0), Some(9.0))] {
            let mut window = Window::open();
            window.size = (30, 8);
            window.app.settings.font_size = points;
            window.app.settings.padding = padding;
            let fonts = effective_font_options(&window.app.settings, 1.0, 1.0);
            window.app.cache = GlyphCache::new(fonts.stack(1.0).unwrap());
            let listener = Listener::new(&window.app);
            let mut link = None;
            let mut drawn = None;
            for (what, panes, parts) in cases {
                let what = format!("{what}, {points:?} points");
                window.show(panes);
                let shown = window.app.visible_app_panes();
                let (_, view) = *shown
                    .iter()
                    .find(|(pane, _)| *pane == Source::Pane(PANE))
                    .unwrap();
                let size = (view.width, view.height);
                if drawn != Some(size) {
                    window.shoot(renderer).assert_app_in(&[], &what);
                    let link = link.get_or_insert_with(|| listener.asked().0);
                    link.draw(size, COLOR);
                    window.receive();
                    drawn = Some(size);
                }
                window.shoot(renderer).assert_app_in(parts, &what);
                assert_eq!(window.pictures().is_empty(), parts.is_empty(), "{what}");
                // Only then can the app draw again.
                window.present(false);
            }
        }
    });
}

/// A pane that changes its size quickly, with an app that answers late, or not at all.
#[test]
fn an_app_is_never_shown_at_another_size_than_its_pane() {
    let mut window = Window::open();
    window.size = (30, 8);
    let listener = Listener::new(&window.app);
    let wide = |cols| [(Some(PANE), area(0, 0, cols, 8, PANE_FOCUSED))];
    window.show(&wide(10));
    let (app, asked) = listener.asked();
    let first = window.view(10, 8, true);
    assert_eq!(asked, Request::Show(first));
    assert_eq!(app.request(), Some(Request::Take));
    assert!(window.pictures().is_empty(), "the app has drawn nothing");
    let first = (first.width, first.height);
    app.draw(first, COLOR);
    window.receive();
    assert_eq!(window.pictures(), [first]);
    window.present(false);
    assert_eq!(app.request(), Some(Request::Presented));

    // The pane becomes wider in three steps, before the app answers.
    let mut sizes = Vec::new();
    for cols in [12, 20, 30] {
        window.show(&wide(cols));
        assert!(window.pictures().is_empty(), "{cols} columns");
        sizes.push(app.asked_size());
    }
    // Each frame lets the app draw the next picture, so one of an old size does not stop it.
    app.draw(sizes[0], COLOR);
    window.receive();
    assert!(window.pictures().is_empty(), "a picture for the first step");
    assert!(window.draws());
    window.present(false);
    assert_eq!(app.request(), Some(Request::Presented));
    // It skips the second step.
    app.draw(sizes[2], COLOR);
    window.receive();
    assert_eq!(window.pictures(), [sizes[2]]);
    window.present(false);
    assert_eq!(app.request(), Some(Request::Presented));

    // One that never draws the new size stays hidden, and the terminal goes on.
    window.show(&wide(25));
    assert_eq!(app.asked_size(), (sizes[2].0 / 30 * 25, sizes[2].1));
    for _ in 0..3 {
        app.draw(sizes[1], COLOR);
        window.receive();
        assert!(window.pictures().is_empty());
        window.present(false);
        assert_eq!(app.request(), Some(Request::Presented));
    }
    window.app.type_text("a".into()).unwrap();
    until("the typed text", || {
        matches!(
            window.session.receive(),
            ClientToServerMsg::Key { .. } | ClientToServerMsg::Action { .. }
        )
        .then_some(())
    });
    // Its picture fits again.
    window.show(&wide(20));
    assert_eq!(window.pictures(), [sizes[1]]);
}

#[test]
fn the_text_of_a_pane_comes_back_when_its_app_leaves() {
    crate::render::renderer::gpu_tests::with_renderer(|renderer| {
        let mut window = Window::open();
        let listener = Listener::new(&window.app);
        window.show(&[(Some(PANE), pane(PANE_FOCUSED))]);
        let text = window.shoot(renderer).pixels;
        let view = window.view(16, 2, true);
        let (app, asked) = listener.asked();
        assert_eq!(asked, Request::Show(view));
        let mut app = Some(app);
        for disconnects in [false, true] {
            let link = app.as_ref().unwrap();
            link.draw((view.width, view.height), COLOR);
            window.receive();
            window
                .shoot(renderer)
                .assert_app_in(&[(1, 0, 16, 2)], "connected");
            window.present(false);
            assert!(!window.draws());
            if disconnects {
                app = None;
            } else {
                link.withdraw();
            }
            window.receive();
            assert!(window.draws(), "nothing else draws the text");
            assert!(window.pictures().is_empty());
            assert!(window.shoot(renderer).pixels == text);
            window.present(false);
        }
    });
}

#[test]
fn a_pane_with_rows_of_its_own_above_its_content_shows_text() {
    let mut window = Window::open();
    let listener = Listener::new(&window.app);
    let panes = [
        (Some(PANE), area(0, 0, 9, 2, PANE_FOCUSED)),
        (Some(OTHER), area(9, 0, 9, 2, 0)),
    ];
    let view = window.view(9, 2, true);
    window.show(&panes);
    let (app, asked) = listener.asked();
    assert_eq!(asked, Request::Show(view));
    assert_eq!(app.request(), Some(Request::Take));
    app.draw((view.width, view.height), COLOR);
    window.receive();
    assert_eq!(window.pictures().len(), 1);

    // A subtitle appears.
    window.show_with_headers(&panes, &[0]);
    assert!(window.pictures().is_empty());
    let others = [(Source::Pane(OTHER), window.view(9, 2, false))];
    assert_eq!(window.app.visible_app_panes(), others);
    assert_eq!(app.request(), Some(Request::Hide));
    // Copying text and restoring the session still need to know the pane.
    assert_eq!(window.app.state.pane_associations().len(), 2);
    window.show(&panes);
    assert_eq!(window.pictures().len(), 1);
    assert_eq!(app.request(), Some(Request::Show(view)));

    // Two panes that say the same, of which one is wrong.
    let twice = [(Some(PANE), panes[0].1), (Some(PANE), panes[1].1)];
    window.show(&twice);
    assert!(window.app.visible_app_panes().is_empty());
    assert!(window.pictures().is_empty());

    // A server that is too old to say which panes have such rows.
    window.show(&panes);
    assert_eq!(window.pictures().len(), 1);
    let mut older = window.agreement.clone();
    older.features &= !caps::PANE_HEADERS;
    window.app.state.negotiate(older, None);
    window.show(&panes);
    assert_eq!(window.app.state.pane_associations().len(), 2);
    assert!(window.app.visible_app_panes().is_empty());
    assert!(window.pictures().is_empty());
}

#[test]
fn an_app_is_only_in_frames_of_its_own_tab_and_connection() {
    let mut window = Window::open();
    let listener = Listener::new(&window.app);
    let tab = [(Some(PANE), pane(PANE_FOCUSED))];
    window.show(&tab);
    let (app, _) = listener.asked();
    let view = window.view(16, 2, true);
    app.draw((view.width, view.height), COLOR);
    window.receive();
    let shown = [(view.width, view.height)];
    assert_eq!(window.pictures(), shown);
    // Another tab, with a pane in the same place. The app does not draw again for the next frame
    // of its own tab.
    window.show(&[(Some(OTHER), pane(PANE_FOCUSED))]);
    assert!(window.pictures().is_empty());
    window.show(&tab);
    assert_eq!(window.pictures(), shown);
    // The window lost its session, and has no frame of the next connection yet.
    let sender = window.app.sender.take();
    assert!(window.pictures().is_empty());
    window.app.sender = sender;
    window.app.connection_geometry.received_frame = false;
    assert!(window.pictures().is_empty());
    window.app.connection_geometry.received_frame = true;
    assert_eq!(window.pictures(), shown);
    // Another machine's pane can have the same name, and recordings have no apps.
    window.app.endpoint = session::Endpoint::Forwarded(Some("host".into()));
    assert!(window.pictures().is_empty());
    window.app.endpoint = session::Endpoint::Local;
    window.app.args.record = Some("frames".into());
    assert!(window.pictures().is_empty());
}

/// A window that takes no part in updates shows apps too.
#[test]
fn every_local_window_asks_which_panes_it_shows() {
    let forwarded = || session::Endpoint::Forwarded(Some("host".into()));
    for (host, endpoint, duration, asks) in [
        (Host::YinzCli, session::Endpoint::Local, None, true),
        (Host::Embedding, session::Endpoint::Local, None, true),
        (Host::Embedding, session::Endpoint::Local, Some(5), false),
        (Host::YinzCli, forwarded(), None, false),
        (Host::Embedding, forwarded(), None, false),
    ] {
        let mut app = switch_app(CliArgs::default());
        app.args.duration_secs = duration;
        let (mut app, mut session) = super::open(app, host, endpoint);
        let agreement = negotiate_capture(&mut app, &mut session);
        let asked = agreement.features & caps::PANE_ASSOCIATIONS != 0;
        assert_eq!(asked, asks, "{:?} {duration:?}", app.endpoint);
        // Every session can have a pane for an app of this computer.
        for feature in [
            caps::PANE_HEADERS,
            caps::APP_PANES,
            caps::LOCKED_MODE,
            caps::APP_KEYS,
        ] {
            let asked = agreement.features & feature != 0;
            assert_eq!(asked, duration.is_none(), "{:?}", app.endpoint);
        }
    }
}

/// How the check for Wayland apps ended.
fn support(app: &App) -> Result<(), String> {
    until("the check for apps", || app.pane_apps.support().cloned())
}

/// Nobody has to ask for it, and the session that a window shows first does not matter.
#[test]
fn every_window_checks_whether_apps_can_run() {
    type Launch = fn(Arc<yinz_runtime::RuntimePaths>) -> Result<()>;
    if yinz_test_support::reexec_test() {
        return;
    }
    let local: Launch = |paths| cli_window(paths, TerminalArgs::default(), CliArgs::default());
    let embedded: Launch =
        |paths| crate::run(paths, TerminalArgs::default(), CliArgs::default()).map(drop);
    let picker: Launch = |paths| remote_switch::launch_picker(paths).map(drop);
    let remote: Launch = |paths| remote_switch::launch_remote(paths).map(drop);
    fn restarted(paths: Arc<yinz_runtime::RuntimePaths>, host: Option<&str>) -> Result<()> {
        let mut state = local_entry_test::route::resume_state();
        state.grant = None;
        state.remote = host
            .map(|host| crate::resume::RemoteResumeTarget::new(host.into(), Default::default()));
        let _session = host
            .is_none()
            .then(|| local_entry_test::route::answer_probe(&paths, &state));
        let records = tempfile::tempdir().unwrap();
        let bound = local_entry_test::route::bound_route(records.path(), &state);
        crate::admit_native_input_with(paths, bound.input, local_entry_test::route::HOOKS).map(drop)
    }
    let after_restart: Launch = |paths| restarted(paths, None);
    let after_remote_restart: Launch = |paths| restarted(paths, Some("host"));
    for (name, launch) in [
        ("local", local),
        ("embedded", embedded),
        ("picker", picker),
        ("remote", remote),
        ("restarted", after_restart),
        ("restarted remote", after_remote_restart),
    ] {
        for keymaps in [None, Some("/missing/keymaps")] {
            let root = yinz_test_support::SyncedFixture::new().unwrap();
            let mut inputs = yinz_runtime::PathInputs::for_root(root.path());
            if let Some(keymaps) = keymaps {
                inputs.keymap_dir = keymaps.into();
            }
            let paths = Arc::new(yinz_runtime::RuntimePaths::resolve(&inputs).unwrap());
            fs::create_dir_all(paths.tmp_dir()).unwrap();
            let (report, checked) = mpsc::channel();
            local_entry_test::route::enter(
                || launch(paths.clone()),
                move |app, _| report.send(support(app)).unwrap(),
            )
            .unwrap_or_else(|error| panic!("{name}: {error:#}"));
            match (keymaps, checked.recv().unwrap()) {
                (None, checked) => assert_eq!(checked, Ok(()), "{name}"),
                (Some(keymaps), Err(reason)) => assert!(reason.contains(keymaps), "{reason}"),
                (Some(_), Ok(())) => panic!("{name}: apps cannot run without keymaps"),
            }
            assert_eq!(fs::read_dir(paths.tmp_dir()).unwrap().count(), 0, "{name}");
        }
    }
}

#[test]
fn a_terminal_works_where_apps_cannot_run() {
    let mut window = Window::configure(|inputs| inputs.keymap_dir = "/missing/keymaps".into());
    window.app.check_app_support();
    let reason = support(&window.app).unwrap_err();
    assert!(reason.contains("/missing/keymaps is missing"), "{reason}");
    window.show(&[(Some(PANE), pane(PANE_FOCUSED))]);
    window.app.type_text("a".into()).unwrap();
    until("the typed text", || {
        matches!(
            window.session.receive(),
            ClientToServerMsg::Key { .. } | ClientToServerMsg::Action { .. }
        )
        .then_some(())
    });
    // The reason stays for whoever asks for an app later.
    assert_eq!(support(&window.app), Err(reason));
    // An app that another computer's user started can still be shown.
    assert_eq!(window.app.visible_app_panes().len(), 1);
}
