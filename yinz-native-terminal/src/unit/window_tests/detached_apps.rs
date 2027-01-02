//! The window's side of the apps that run outside any pane (#1664). The app's side is made by hand,
//! as in `pane_apps.rs`. `src/unit/detached_apps.rs` tests both real sides.
use super::{
    pane_apps::{Link, Listener, Request, Window, GREETING},
    *,
};
use std::collections::BTreeSet;
use yinz_display::AppId;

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
        let name = format!("app-{number:016x}");
        let listener = Listener::named(&window.app, &name);
        let host = host.map_or("null".to_owned(), |host| format!("\"{host}\""));
        let record =
            format!(r#"{{"app":"{name}","program":"editor","host":{host},"session":"{session}"}}"#);
        let directory = window.app.paths.app_socket_dir();
        let unfinished = directory.join("record");
        fs::write(&unfinished, record).unwrap();
        fs::rename(unfinished, directory.join(format!("{name}.json"))).unwrap();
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

#[test]
fn an_app_closes_only_if_its_attached_session_has_no_pane_for_it() {
    let mut window = Window::open();
    let local = || session::Endpoint::Local;
    let mut apps = [1, 2, 3].map(|number| FakeApp::new(&window, number, None, "main"));
    apps[2].settled = false;
    window.show(&[]);
    window.attach(local(), "main");
    window.has(&mut apps, &[(1, true), (2, true), (3, false)]);
    let none = BTreeSet::new();
    let second = BTreeSet::from([apps[1].id.clone()]);

    // The third app's pane came after the question.
    let asked = window.app.expected_app_panes();
    apps[2].settle();
    window.has(&mut apps, &[(1, true), (2, true), (3, true)]);
    window.app.close_apps_without_pane(asked, &second);
    assert_eq!(apps[0].request(), Request::Close);

    // The session was lost after the question, and the window is back or not.
    let asked = window.app.expected_app_panes();
    window.attach(local(), "main");
    window.app.close_apps_without_pane(asked, &none);
    let asked = window.app.expected_app_panes();
    let sender = window.app.sender.take();
    window.app.close_apps_without_pane(asked, &none);
    window.app.follow_pane_apps();
    window.app.sender = sender;
    // The window kept its apps meanwhile. Each of them gets only this one request.
    window.app.opened_app_pane(&apps[1].id);
    window.app.opened_app_pane(&apps[2].id);
    assert_eq!(apps[1].request(), Request::Opened);
    assert_eq!(apps[2].request(), Request::Opened);

    window.app.close_detached_app(&apps[1].id);
    assert_eq!(apps[1].request(), Request::Close);
    let asked = window.app.expected_app_panes();
    window.app.close_apps_without_pane(asked, &second);
    assert_eq!(apps[2].request(), Request::Close);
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
