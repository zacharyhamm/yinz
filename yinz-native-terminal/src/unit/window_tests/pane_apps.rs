//! The window's side of the apps in its panes. Here the app's side is made by hand, so a test
//! sees each packet. `yinz-display` tests both real sides.
use super::*;
use nix::{
    errno::Errno,
    fcntl::{fcntl, FcntlArg, SealFlag},
    sys::{
        memfd::{memfd_create, MFdFlags},
        socket::{
            accept4, bind, listen, recv, sendmsg, socket, AddressFamily, Backlog, ControlMessage,
            MsgFlags, SockFlag, SockType, UnixAddr,
        },
    },
};
use std::{
    io::{IoSlice, Write},
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
};
use yinz_display::View;
use yinz_types::{
    internal_ids::TerminalId,
    render_negotiation as caps,
    structured_render::{
        FrameBuilder, GeometryRecord, PaneAssociation, PaneRect, PANE_FOCUSED, PANE_SELECTABLE,
    },
};

const PANE: [u8; 12] = *b"012345abcdef";
const OTHER: [u8; 12] = *b"fedcba543210";

/// What an app says to every window first.
pub(super) const GREETING: &[u8] = b"yinz-app\x01\0\0\0";

/// A pane of the 18 by 2 window with a border on its left and right.
fn pane(flags: u8) -> PaneRect {
    PaneRect {
        cols: 18,
        rows: 2,
        left: 1,
        right: 1,
        flags: PANE_SELECTABLE | flags,
        ..Default::default()
    }
}

pub(super) struct Window {
    pub(super) app: App,
    pub(super) session: Peer,
    wakes: Receiver<u64>,
    frames: u32,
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
        negotiate_capture(&mut app, &mut session);
        app.connection_geometry.received_frame = false;
        Self {
            app,
            session,
            wakes,
            frames: 0,
            _root: root,
        }
    }

    /// Show these panes, and run the end of an event loop's turn.
    pub(super) fn show(&mut self, panes: &[(Option<[u8; 12]>, PaneRect)]) {
        self.frames += 1;
        let mut frame = FrameBuilder::new(18, 2, self.frames.into());
        frame.set_full_repaint(true);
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
        self.session.message(
            &mut self.app,
            ServerToClientMsg::RenderFrame {
                frame: frame.finish(),
            },
        );
        self.app.follow_pane_apps();
    }

    /// A view of this many cells.
    fn view(&self, cols: u32, rows: u32, focused: bool) -> View {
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
}

/// The socket of an app.
pub(super) struct Listener(OwnedFd);

/// The app's end of one connection.
#[derive(Debug)]
pub(super) struct Link(OwnedFd);

#[derive(Debug, PartialEq)]
pub(super) enum Request {
    Show(View),
    Hide,
    Presented,
    Take,
    Opened,
    Close,
}

fn retry<T>(what: &str, mut call: impl FnMut() -> nix::Result<T>) -> T {
    until(what, || match call() {
        Ok(result) => Some(result),
        Err(Errno::EAGAIN) => None,
        Err(error) => panic!("{what}: {error}"),
    })
}

impl Listener {
    fn new(app: &App) -> Self {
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

    /// A connection that waits.
    pub(super) fn accept(&self) -> nix::Result<Link> {
        let flags = SockFlag::SOCK_NONBLOCK | SockFlag::SOCK_CLOEXEC;
        let link = accept4(self.0.as_raw_fd(), flags)?;
        // SAFETY: accept4 returned this new descriptor, which nothing else owns.
        Ok(Link(unsafe { OwnedFd::from_raw_fd(link) }))
    }

    /// The connection that asks for the app, and what it asks. A window first connects to every
    /// socket once, to see whether its app still runs.
    fn asked(&self) -> (Link, Request) {
        loop {
            let link = retry("a connection", || self.accept());
            if link.send(GREETING, None).is_ok()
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

    /// Send a picture of two pixels.
    fn draw(&self, pixels: [u32; 2]) {
        let flags = MFdFlags::MFD_ALLOW_SEALING | MFdFlags::MFD_CLOEXEC;
        let memory = memfd_create("test-app", flags).unwrap();
        let bytes: Vec<u8> = pixels
            .iter()
            .flat_map(|pixel| pixel.to_ne_bytes())
            .collect();
        fs::File::from(memory.try_clone().unwrap())
            .write_all(&bytes)
            .unwrap();
        fcntl(&memory, FcntlArg::F_ADD_SEALS(SealFlag::F_SEAL_SHRINK)).unwrap();
        self.send(b"\x01\x02\0\0\0\x01\0\0\0\0\0\0\0", Some(&memory))
            .unwrap();
    }

    /// The next request. None once the window is gone.
    fn request(&self) -> Option<Request> {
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
            kind => panic!("unknown request {kind}"),
        }))
    }
}

#[test]
fn apps_are_looked_for_in_the_local_panes_on_screen() {
    let mut window = Window::open();
    assert!(window.app.visible_app_panes().is_empty(), "no frame yet");
    window.show(&[(Some(PANE), pane(PANE_FOCUSED)), (Some(OTHER), pane(0))]);
    let shown = [
        (PANE, window.view(16, 2, true)),
        (OTHER, window.view(16, 2, false)),
    ];
    assert_eq!(window.app.visible_app_panes(), shown);
    window.app.set_focused(false).unwrap();
    let behind = [
        (PANE, window.view(16, 2, false)),
        (OTHER, window.view(16, 2, false)),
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
    app.draw([1, 2]);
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
    app.draw([3, 4]);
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
