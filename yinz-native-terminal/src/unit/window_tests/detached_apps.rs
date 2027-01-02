//! The window's side of the apps that run outside any pane (#1664). The app's side is made by hand,
//! as in `pane_apps.rs`. `src/unit/detached_apps.rs` tests both real sides, with a real session.
use super::{
    pane_apps::{pane, Link, Listener, Request, Window, GREETING},
    *,
};
use crate::window::{detached_apps::Pane, pane_apps::Source};
use yinz_display::AppId;
use yinz_types::{
    app_pane::{AppPane, AppPaneId, AppPaneRequest},
    internal_ids::TerminalId,
    render_negotiation::APP_PANES,
    structured_render::{
        AppPanePlace::{self, Missing},
        AppPanes, PANE_FOCUSED,
    },
};

const HIDDEN: AppPanePlace = AppPanePlace::Hidden {
    terminal: TerminalId::new(7),
};
const VISIBLE: AppPanePlace = AppPanePlace::Visible {
    pane: 0,
    terminal: TerminalId::new(7),
};

fn answer(question: u64, apps: &[(u64, AppPanePlace)]) -> AppPanes {
    AppPanes {
        question,
        apps: apps
            .iter()
            .map(|(app, place)| (AppPaneId::new(*app), *place))
            .collect(),
    }
}

const SETTLED: &[u8] = b"\x03\0\0\0\0\0\0\0\0\0\0\0\0";

/// An app of a session, with its record.
struct FakeApp {
    id: AppId,
    listener: Listener,
    links: Vec<Link>,
    /// No window is opening the app's pane.
    settled: bool,
}

impl FakeApp {
    fn new(window: &Window, number: u8, host: Option<&str>, session: &str) -> Self {
        let (name, listener) = Listener::recorded(&window.app, number, host, session);
        Self {
            id: AppId::parse(&name).unwrap(),
            listener,
            links: Vec::new(),
            settled: true,
        }
    }

    /// Greet every window that came, and take the next request of any of them.
    fn turn(&mut self) -> Option<Request> {
        while let Ok(link) = self.listener.accept() {
            // A window first connects once to see whether the app still runs, and is gone again.
            let greeted = link.send(GREETING, None).is_ok();
            if greeted && (!self.settled || link.send(SETTLED, None).is_ok()) {
                self.links.push(link);
            }
        }
        let mut request = None;
        self.links.retain(|link| match link.receive() {
            Ok(Some(received)) => {
                assert_eq!(request.replace(received), None);
                true
            },
            Ok(None) => false,
            Err(error) => error == nix::errno::Errno::EAGAIN,
        });
        request
    }

    fn settle(&mut self) {
        self.settled = true;
        for link in &self.links {
            link.send(SETTLED, None).unwrap();
        }
    }

    fn request(&mut self) -> Request {
        until("a request", || self.turn())
    }
}

impl Window {
    /// Look for the apps of `session` on another connection.
    fn attach(&mut self, endpoint: session::Endpoint, session: &str) {
        self.app.endpoint = endpoint;
        self.app.args.session_name = Some(session.into());
        self.app.connection_id += 1;
        self.app.follow_pane_apps();
    }

    /// Run `apps` until the window has exactly these, each with whether it has settled.
    fn has(&mut self, apps: &mut [FakeApp], expected: &[(u8, bool)]) {
        until("the apps", || {
            for app in &mut *apps {
                assert_eq!(app.turn(), None);
            }
            self.app.receive_pane_apps();
            let running = self.app.detached_apps.running.iter();
            let running: Vec<_> = running
                .map(|(app, running)| {
                    assert_eq!(running.program, "editor");
                    (app.to_string(), running.settled)
                })
                .collect();
            let expected = expected
                .iter()
                .map(|(number, settled)| (format!("app-{number:016x}"), *settled));
            running.into_iter().eq(expected).then_some(())
        });
    }

    /// Say where the panes of apps are, in a frame that shows none of them.
    fn answer(&mut self, question: u64, apps: &[(u64, AppPanePlace)]) {
        self.answer = Some(answer(question, apps));
        self.show(&[]);
    }

    /// What the session was asked about the panes of apps since the last call.
    fn asked(&mut self) -> Vec<AppPaneRequest> {
        self.app.action(Action::NoOp).unwrap();
        let mut asked = Vec::new();
        loop {
            match self.session.receive() {
                ClientToServerMsg::Action {
                    action: Action::NoOp,
                    ..
                } => return asked,
                ClientToServerMsg::AppPane(request) => asked.push(request),
                _ => {},
            }
        }
    }

    /// The number of the last question, which is about these apps. Nothing else was asked.
    fn question(&mut self, expected: &[u64]) -> u64 {
        let mut asked = self.asked();
        let Some(AppPaneRequest::Find { question, apps }) = asked.pop() else {
            panic!("no question about {expected:?}");
        };
        let expected: Vec<_> = expected.iter().map(|app| AppPaneId::new(*app)).collect();
        assert_eq!(apps, expected);
        let questions = |request: &AppPaneRequest| matches!(request, AppPaneRequest::Find { .. });
        assert!(asked.iter().all(questions), "{asked:?}");
        question
    }

    /// Nothing was asked of these apps.
    #[track_caller]
    fn keeps(&mut self, apps: &mut [FakeApp]) {
        self.app.follow_pane_apps();
        let Some(running) = self.app.pane_apps.running_mut() else {
            panic!("no apps");
        };
        running.flush(Duration::from_secs(30));
        for app in apps {
            assert_eq!(app.turn(), None);
        }
    }

    /// The window says that it ended the app with the last answer, and so does not say it again.
    #[track_caller]
    fn says_closed(&mut self) {
        let notice = self.app.switch_notice.take();
        assert_eq!(
            notice.as_deref(),
            Some("Closed editor, because this session has no pane for it · Esc dismisses")
        );
    }

    /// Make this window the one that started the app.
    fn start(&mut self, app: u64) {
        let running = &mut self.app.detached_apps.running;
        running.get_mut(&AppPaneId::new(app)).unwrap().pane = Pane::Wanted;
        self.app.follow_pane_apps();
    }

    fn rename(&mut self, name: &str) {
        let renamed = ServerToClientMsg::RenamedSession { name: name.into() };
        self.session.message(&mut self.app, renamed);
        self.app.follow_pane_apps();
    }
}

fn forwarded(host: Option<&str>) -> session::Endpoint {
    session::Endpoint::Forwarded(host.map(str::to_owned))
}

/// Sessions with the same name on several computers each keep their own apps.
#[test]
fn a_window_has_the_apps_of_its_session_on_its_host() {
    let mut window = Window::open();
    let mut apps = [
        FakeApp::new(&window, 1, None, "main"),
        FakeApp::new(&window, 2, Some("host"), "main"),
        FakeApp::new(&window, 3, Some("other"), "main"),
        FakeApp::new(&window, 4, None, "another"),
    ];
    window.app.args.session_name = Some("main".into());
    // Nothing to find before the session is there.
    window.app.follow_pane_apps();
    assert!(window.app.detached_apps.followed.is_none());
    window.show(&[]);
    window.has(&mut apps, &[(1, true)]);
    window.attach(forwarded(Some("host")), "main");
    window.has(&mut apps, &[(2, true)]);
    window.attach(forwarded(None), "main");
    window.has(&mut apps, &[]);
    let refused = window.app.start_detached_app("true".into(), Vec::new());
    assert!(refused.unwrap_err().to_string().contains("which computer"));
    window.attach(session::Endpoint::Local, "another");
    window.has(&mut apps, &[(4, true)]);

    // An app that starts later, in another window.
    apps[0] = FakeApp::new(&window, 5, None, "another");
    apps[0].settled = false;
    window.has(&mut apps, &[(4, true), (5, false)]);
    let [_, .., app] = &mut apps;
    // The socket first, or the window can connect again to an app that no longer answers.
    fs::remove_file(window.app.paths.app_socket_dir().join(app.id.as_str())).unwrap();
    app.links.clear();
    window.has(&mut apps[..1], &[(5, false)]);

    // A capture is no window that a user works in.
    window.app.args.headless = true;
    window.attach(session::Endpoint::Local, "main");
    window.has(&mut apps[..1], &[(5, false)]);
}

/// The app runs until the session says, in an answer to a question of this connection, that no tab has
/// a pane for it, and only once no window is still opening one.
#[test]
fn app_pane_that_is_gone_closes_its_app() {
    let mut window = Window::open();
    let local = || session::Endpoint::Local;
    let mut apps = [1, 2, 3].map(|number| FakeApp::new(&window, number, None, "main"));
    apps[2].settled = false;
    window.show(&[]);
    window.attach(local(), "main");
    window.has(&mut apps, &[(1, true), (2, true), (3, false)]);
    let question = window.question(&[1, 2, 3]);
    window.answer(question, &[(1, HIDDEN)]);
    window.answer(question, &[(1, HIDDEN), (2, HIDDEN), (3, Missing)]);
    window.keeps(&mut apps);
    window.answer(question, &[(1, Missing), (2, HIDDEN), (3, Missing)]);
    assert_eq!(apps[0].request(), Request::Close);
    // It can take a while to close, and is not asked twice.
    window.answer(question, &[(1, Missing), (2, HIDDEN), (3, Missing)]);
    window.keeps(&mut apps);
    assert_eq!(window.app.switch_notice, None, "the user closed the pane");

    // The third one's pane came after the question.
    apps[2].settle();
    window.has(&mut apps, &[(1, true), (2, true), (3, true)]);
    let next = window.question(&[1, 2, 3]);
    window.answer(question, &[(3, Missing)]);
    window.keeps(&mut apps);

    // The session was lost after the question, and the window is back or not.
    window.answer = Some(answer(next, &[(2, Missing), (3, Missing)]));
    let sender = window.app.sender.take();
    window.app.follow_pane_apps();
    window.keeps(&mut apps);
    window.app.sender = sender;
    window.attach(local(), "main");
    window.show(&[]);
    window.keeps(&mut apps);
    let last = window.question(&[1, 2, 3]);
    window.answer(last, &[(2, HIDDEN), (3, Missing)]);
    assert_eq!(apps[2].request(), Request::Close);
    window.keeps(&mut apps[..2]);
    window.says_closed();
}

/// A restored session has no pane for any app. Nobody closed those, so the window explains itself.
#[test]
fn app_pane_that_a_restored_session_lost_is_explained() {
    let mut window = Window::open();
    let mut apps = [1, 2].map(|number| FakeApp::new(&window, number, None, "main"));
    window.show(&[]);
    window.attach(session::Endpoint::Local, "main");
    window.has(&mut apps, &[(1, true), (2, true)]);
    let question = window.question(&[1, 2]);
    window.answer(question, &[(1, HIDDEN), (2, HIDDEN)]);
    window.keeps(&mut apps);

    window.attach(session::Endpoint::Local, "main");
    window.app.switch_notice = Some("Reattached to main".into());
    let question = window.question(&[1, 2]);
    window.answer(question, &[(1, Missing), (2, Missing)]);
    for app in &mut apps {
        assert_eq!(app.request(), Request::Close);
    }
    let closed = "Closed editor, because this session has no pane for it · Esc dismisses";
    let expected = format!("Reattached to main\n{closed}\n{closed}");
    assert_eq!(window.app.switch_notice.take(), Some(expected));
    window.answer(question, &[(1, Missing), (2, Missing)]);
    assert_eq!(window.app.switch_notice, None, "once is enough");
}

/// A window that is back in the session finds the pane, or that it was closed meanwhile.
#[test]
fn app_pane_is_asked_for_only_once() {
    let mut window = Window::open();
    let mut apps = [1, 2].map(|number| FakeApp::new(&window, number, None, "main"));
    for app in &mut apps {
        app.settled = false;
    }
    window.show(&[]);
    window.attach(session::Endpoint::Local, "main");
    window.has(&mut apps, &[(1, false), (2, false)]);
    window.question(&[1, 2]);
    // As for an app that this window started.
    window.start(1);
    let started = window.asked();
    let opened = AppPaneRequest::Open(AppPane::new(AppPaneId::new(1), "editor"));
    assert_eq!(started[0], opened);
    assert!(matches!(&started[1..], [AppPaneRequest::Find { .. }]));
    window.app.follow_pane_apps();
    assert_eq!(window.asked(), []);

    window.attach(session::Endpoint::Local, "main");
    let question = window.question(&[1, 2]);
    window.answer(question, &[(1, HIDDEN)]);
    assert_eq!(apps[0].request(), Request::Opened);
    window.answer(question, &[(1, HIDDEN), (2, HIDDEN)]);
    window.keeps(&mut apps);
    // The user closed it before any window knew that the app had settled.
    window.answer(question, &[(1, Missing), (2, Missing)]);
    assert_eq!(apps[0].request(), Request::Close);
    assert_eq!(window.app.switch_notice, None);

    // The session had no pane for it, or lost the request with the connection.
    window.start(2);
    let started = window.asked();
    assert!(matches!(
        &started[..],
        [AppPaneRequest::Open(_), AppPaneRequest::Find { .. }]
    ));
    window.attach(session::Endpoint::Local, "main");
    let question = window.question(&[1, 2]);
    window.answer(question, &[(2, Missing)]);
    assert_eq!(apps[1].request(), Request::Close);
    window.keeps(&mut apps);
    window.says_closed();
}

/// The app can end in the window that shows it, or before this window came.
#[test]
fn app_pane_closes_after_its_app_and_only_then_the_record_goes() {
    let mut window = Window::open();
    let app = FakeApp::new(&window, 1, None, "main");
    let record = window
        .app
        .paths
        .app_socket_dir()
        .join(format!("{}.json", app.id));
    let mut apps = [app, FakeApp::new(&window, 2, None, "main")];
    window.show(&[]);
    window.attach(session::Endpoint::Local, "main");
    window.has(&mut apps, &[(1, true), (2, true)]);
    let question = window.question(&[1, 2]);
    window.answer(question, &[(1, HIDDEN), (2, HIDDEN)]);
    window.keeps(&mut apps);
    let [app, mut other] = apps;
    let FakeApp {
        links, listener, ..
    } = app;
    drop(listener);
    drop(links);
    let others = std::slice::from_mut(&mut other);
    window.has(others, &[(2, true)]);
    // The last question is still good.
    let close = AppPaneRequest::Close(AppPaneId::new(1));
    assert_eq!(window.asked(), std::slice::from_ref(&close));
    window.answer(question, &[(1, HIDDEN), (2, HIDDEN)]);
    window.keeps(others);
    assert_eq!(window.asked(), []);
    assert!(record.exists());

    // The next window of the session.
    window.attach(session::Endpoint::Local, "another");
    window.has(others, &[]);
    window.attach(session::Endpoint::Local, "main");
    window.has(others, &[(2, true)]);
    let mut requests = Vec::new();
    until("the ended app", || {
        window.app.receive_pane_apps();
        requests.extend(window.asked());
        requests.contains(&close).then_some(())
    });
    let Some(AppPaneRequest::Find { question, apps }) = requests.pop() else {
        panic!("unexpected {requests:?}");
    };
    assert_eq!(apps, [1, 2].map(AppPaneId::new));
    assert!(record.exists());
    window.answer(question, &[(1, Missing), (2, HIDDEN)]);
    until("the record to go", || (!record.exists()).then_some(()));
    window.keeps(others);
    window.question(&[2]);
}

/// The session decides where the app is, but not which one.
#[test]
fn app_pane_shows_only_an_app_of_its_own_session() {
    for (endpoint, host) in [
        (session::Endpoint::Local, None),
        (forwarded(Some("host")), Some("host")),
    ] {
        let mut window = Window::open();
        let mut apps = [
            FakeApp::new(&window, 1, host, "main"),
            FakeApp::new(&window, 2, host, "another"),
            FakeApp::new(&window, 3, Some("other"), "main"),
        ];
        window.show(&[]);
        window.attach(endpoint, "main");
        window.has(&mut apps, &[(1, true)]);
        let question = window.question(&[1]);
        let panes = [(None, pane(PANE_FOCUSED))];
        for (foreign, what) in [(2, "session"), (3, "host"), (4, "unknown")] {
            window.answer = Some(answer(question, &[(foreign, VISIBLE)]));
            window.show(&panes);
            assert!(window.app.visible_app_panes().is_empty(), "{what}");
            window.keeps(&mut apps);
        }

        window.answer = Some(answer(question, &[(1, VISIBLE)]));
        window.show(&panes);
        let view = window.view(16, 2, true);
        let source = Source::Detached(AppPaneId::new(1));
        assert_eq!(window.app.visible_app_panes(), [(source, view)]);
        assert_eq!(apps[0].request(), Request::Show(view));
        assert_eq!(apps[0].request(), Request::Take);
        apps[0].links[0].draw((view.width, view.height), 0xff10_78dc);
        until("the picture", || {
            window.app.receive_pane_apps();
            (window.pictures() == [(view.width, view.height)]).then_some(())
        });

        // Rows of the session's own are above the content.
        window.show_with_headers(&panes, &[0]);
        assert!(window.pictures().is_empty());
        assert_eq!(apps[0].request(), Request::Hide);
        window.show(&panes);
        assert_eq!(window.pictures().len(), 1);
        // The next session says the same before the window has even asked it.
        window.app.connection_id += 1;
        assert!(window.pictures().is_empty());
    }
}

#[test]
fn app_pane_is_nothing_that_an_older_session_hears_of() {
    let mut window = Window::open();
    let mut apps = [1, 2].map(|number| FakeApp::new(&window, number, None, "main"));
    let mut older = window.agreement.clone();
    older.features &= !APP_PANES;
    window.show(&[]);
    window.app.state.negotiate(older, None);
    window.attach(session::Endpoint::Local, "main");
    window.has(&mut apps, &[(1, true), (2, true)]);
    let refused = window.app.start_detached_app("true".into(), Vec::new());
    assert!(refused
        .unwrap_err()
        .to_string()
        .contains("no panes for apps"));
    let [app, mut other] = apps;
    let record = window
        .app
        .paths
        .app_socket_dir()
        .join(format!("{}.json", app.id));
    drop(app);
    until("the record to go", || {
        window.app.receive_pane_apps();
        (!record.exists()).then_some(())
    });
    window.keeps(std::slice::from_mut(&mut other));
    assert_eq!(window.asked(), []);
}

/// The session ends with its last pane, and no window can ask it any more.
#[test]
fn app_pane_of_a_session_that_ended_closes_its_app() {
    for (reason, closes) in [
        (ExitReason::Normal, false),
        (ExitReason::SessionEnded, true),
    ] {
        let mut window = Window::open();
        let mut app = FakeApp::new(&window, 1, None, "main");
        window.show(&[]);
        window.attach(session::Endpoint::Local, "main");
        window.has(std::slice::from_mut(&mut app), &[(1, true)]);
        let exit = ServerToClientMsg::Exit {
            exit_reason: reason,
        };
        let mut exited = false;
        window.app.handle_message(exit, || exited = true).unwrap();
        assert!(exited);
        // The window waited until the app had the request.
        let expected = closes.then_some(Request::Close);
        assert_eq!(app.turn(), expected);
    }
}

#[test]
fn apps_follow_the_new_name_of_their_session() {
    let mut window = Window::open();
    let mut apps = [
        FakeApp::new(&window, 1, None, "main"),
        FakeApp::new(&window, 2, Some("host"), "main"),
    ];
    let record = |window: &Window, app: &FakeApp| {
        let path = window.app.paths.app_socket_dir();
        fs::read_to_string(path.join(format!("{}.json", app.id))).unwrap()
    };
    window.show(&[]);
    window.attach(session::Endpoint::Local, "main");
    window.has(&mut apps, &[(1, true)]);
    window.rename("new");
    assert_eq!(window.app.detached_apps.running.len(), 1, "still connected");
    until("the new name", || {
        record(&window, &apps[0])
            .contains(r#""session":"new""#)
            .then_some(())
    });
    assert!(record(&window, &apps[1]).contains(r#""session":"main""#));

    // An update gives the old server a name of its own for a while.
    window.rename(".retired-00000000-0000-0000-0000-000000000000");
    window.attach(session::Endpoint::Local, "new");
    window.has(&mut apps, &[(1, true)]);
    assert!(record(&window, &apps[0]).contains(r#""session":"new""#));
}

/// The reason is known before the window hears of a start that failed.
#[test]
fn a_window_goes_on_after_an_app_that_did_not_start() {
    let mut window = Window::open();
    window.show(&[]);
    // The test binary is no `yinz`: it knows no such argument, and ends.
    let start = window
        .app
        .start_detached_app("editor".into(), vec!["secret".into()]);
    assert_eq!(start.unwrap(), 1);
    window.receive();
    assert!(window.app.detached_apps.running.is_empty());
    assert!(window.app.error.is_none());
}
