//! Real processes, each with a real app. This test binary is both of them.
use super::*;
use crate::{apps::OwnApp, Apps, Event, View};
use smithay::reexports::rustix::process::{kill_process, test_kill_process, Pid, RawPid, Signal};
use std::{
    cell::RefCell,
    collections::BTreeMap,
    os::{
        fd::AsFd,
        unix::net::{UnixListener, UnixStream},
    },
    sync::{Arc, Weak},
};
use tempfile::TempDir;
use yinz_test_support::default_timeout;

const DESKTOP: &str = "YINZ_DISPLAY_TEST_DESKTOP";

/// Not a test of its own: the launcher of the other tests starts it as the process of an app.
#[test]
fn process() {
    let args: Vec<_> = std::env::args_os().skip_while(|arg| arg != "--").collect();
    let [_, sockets, command, args @ ..] = &args[..] else {
        return;
    };
    let run = || {
        let desktop = std::env::var_os(DESKTOP)
            .map(UnixStream::connect)
            .transpose()?;
        let launch = Detached {
            command,
            args,
            keymaps: "/usr/share/X11/xkb".as_ref(),
            sockets: sockets.as_ref(),
            desktop: desktop.map(OwnedFd::from),
            clipboard: None,
        };
        let window = std::io::stdin().as_fd().try_clone_to_owned()?;
        run_detached(launch, window, || {
            let null = std::fs::File::open("/dev/null")?;
            rustix::stdio::dup2_stdin(&null)?;
            rustix::stdio::dup2_stderr(&null)?;
            Ok(())
        })
    };
    std::process::exit(run().unwrap_or_else(|error| {
        eprintln!("Error: {error:#}");
        1
    }));
}

/// A launcher whose process detaches as the real one does: the shell ends at once.
fn launcher(desktop: Option<&Path>) -> Launcher {
    let script = r#"exec 3<&0; "$@" <&3 3<&- &"#;
    let binary = std::env::current_exe().unwrap();
    let mut args: Vec<OsString> = ["-c", script, "sh", "env"].map(OsString::from).into();
    if let Some(desktop) = desktop {
        args.push(format!("{DESKTOP}={}", desktop.display()).into());
    }
    args.push(binary.into());
    args.extend(["--exact", "detached::tests::process", "--nocapture", "--"].map(OsString::from));
    Launcher {
        program: "/bin/sh".into(),
        args,
    }
}

struct Computer {
    sockets: PathBuf,
    root: TempDir,
}

struct Window {
    apps: Apps,
    /// Gone once the thread that looks for the apps has ended.
    thread: Weak<()>,
    events: RefCell<Vec<Event>>,
}

/// An app that writes its pid, and that of its process.
struct Started {
    id: AppId,
    app: Pid,
    process: Pid,
}

fn owner(host: Option<&str>, session: &str) -> Owner {
    Owner {
        host: host.map(str::to_owned),
        session: session.to_owned(),
    }
}

fn wait<T>(what: &str, mut done: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + default_timeout();
    loop {
        if let Some(result) = done() {
            return result;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::park_timeout(Duration::from_millis(5));
    }
}

fn runs(process: Pid) -> bool {
    test_kill_process(process).is_ok()
}

/// The window of an app's session hears this when the app answers.
fn found(app: &AppId) -> Event {
    Event::Found(OwnApp {
        id: app.clone(),
        program: "env".to_owned(),
        takes_keys: true,
    })
}

impl Started {
    fn ends(&self) {
        wait("the app and its process to end", || {
            (!runs(self.app) && !runs(self.process)).then_some(())
        });
    }
}

impl Computer {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        Self {
            sockets: root.path().join("apps"),
            root,
        }
    }

    fn window(&self, owner: Owner) -> Window {
        let running = Arc::new(());
        let thread = Arc::downgrade(&running);
        let wake = move || Arc::strong_count(&running) > 0;
        let mut apps = Apps::start(self.sockets.clone(), wake).unwrap();
        assert!(apps.follow(Some(owner)));
        Window {
            apps,
            thread,
            events: RefCell::default(),
        }
    }

    fn files(&self) -> Vec<PathBuf> {
        let files = self.sockets.read_dir().unwrap();
        files.map(|file| file.unwrap().path()).collect()
    }

    fn record(&self, app: &AppId) -> String {
        std::fs::read_to_string(self.sockets.join(app.record())).unwrap()
    }

    /// Start the test app in this window.
    fn start(&self, window: &mut Window, part: &str) -> Started {
        self.start_with(window, part, &launcher(None))
    }

    fn start_with(&self, window: &mut Window, part: &str, launcher: &Launcher) -> Started {
        let pids = self.root.path().join("pids");
        let binary = std::env::current_exe().unwrap();
        let script = r#"echo $$ $PPID > "$0.new" && mv "$0.new" "$0" && exec "$@""#;
        let part = format!("{}={part}", crate::tests::APP_PART);
        let mut args: Vec<OsString> = vec![part.into(), "sh".into(), "-c".into(), script.into()];
        args.extend([pids.clone().into(), binary.into()]);
        args.extend(["--exact", "tests::app", "--nocapture", "secret"].map(OsString::from));
        let start = window
            .apps
            .launch(launcher, "/usr/bin/env".into(), args)
            .unwrap();
        let OwnApp {
            id,
            program,
            takes_keys,
        } = window.started(start).unwrap();
        assert!(takes_keys);
        assert_eq!(program, "env");
        let written = wait("the app's pid", || std::fs::read_to_string(&pids).ok());
        std::fs::remove_file(&pids).unwrap();
        let mut written = written
            .split_whitespace()
            .map(|pid| Pid::from_raw(pid.parse::<RawPid>().unwrap()).unwrap());
        Started {
            id,
            app: written.next().unwrap(),
            process: written.next().unwrap(),
        }
    }

    /// Nothing of this app is left.
    fn assert_gone(&self, started: &Started) {
        started.ends();
        assert_eq!(self.files(), [] as [PathBuf; 0]);
    }

    /// The app ended by itself, and its session can still have a pane for it. A window that has
    /// closed the pane removes the rest.
    fn assert_leaves_record(&self, started: &Started, window: &Window) {
        started.ends();
        assert_eq!(self.files(), [self.sockets.join(started.id.record())]);
        window.apps.forget(&started.id);
        wait("the record to go", || self.files().is_empty().then_some(()));
    }
}

impl Window {
    /// Close the window, and wait until it can no longer notice the end of an app. Its thread
    /// goes on for a moment, and would remove what a killed app left.
    fn close(self) {
        let Self { apps, thread, .. } = self;
        drop(apps);
        wait("the window's thread to end", || {
            (thread.strong_count() == 0).then_some(())
        });
    }

    /// Wait for an event that `accept` takes, now or before.
    fn event<T>(&self, what: &str, accept: impl Fn(&Event) -> Option<T>) -> T {
        wait(what, || {
            self.events.borrow_mut().extend(self.apps.events());
            self.events.borrow().iter().find_map(&accept)
        })
    }

    fn hears(&self, event: &Event) {
        self.event(&format!("{event:?}"), |heard| {
            (heard == event).then_some(())
        });
    }

    fn has_heard(&self, event: &Event) -> bool {
        self.events.borrow_mut().extend(self.apps.events());
        self.events.borrow().contains(event)
    }

    fn finds(&self, started: &Started) {
        self.hears(&found(&started.id));
    }

    fn settles(&self, started: &Started) {
        self.hears(&Event::Settled(started.id.clone()));
    }

    fn loses(&self, started: &Started) {
        self.hears(&Event::Ended(started.id.clone()));
    }

    fn started(&self, start: u64) -> Result<OwnApp, String> {
        self.event("the app's start", |event| match event {
            Event::Started { start: of, result } if *of == start => Some(result.clone()),
            _ => None,
        })
    }

    /// Show the app as visible, and wait until it has drawn itself in the space that it has.
    fn shows(&self, app: &AppId) {
        let view = View {
            width: 64,
            height: 48,
            focused: true,
        };
        self.apps.show(BTreeMap::from([(app.to_string(), view)]));
        wait("a picture", || {
            self.apps.news().find_map(|news| {
                self.apps.presented(news.connection);
                let picture = news.picture.filter(|_| news.pane == app.as_str())?;
                ((picture.width(), picture.height()) == (64, 48)).then_some(())
            })
        });
    }
}

#[test]
fn an_app_goes_on_without_its_window_until_it_is_closed() {
    let computer = Computer::new();
    let mut first = computer.window(owner(None, "main"));
    let app = computer.start(&mut first, "frames");
    first.apps.opened(&app.id);
    first.settles(&app);
    let record = computer.record(&app.id);
    assert!(
        !record.contains("secret") && !record.contains("frames"),
        "{record}"
    );
    drop(first);

    let second = computer.window(owner(None, "main"));
    second.finds(&app);
    second.settles(&app);
    second.shows(&app.id);
    assert!(runs(app.app) && runs(app.process));
    // A hidden app's end is heard as well.
    second.apps.show(BTreeMap::new());
    second.apps.close(&app.id);
    second.loses(&app);
    computer.assert_gone(&app);
}

#[test]
fn an_app_that_cannot_start_says_why_and_leaves_nothing() {
    let computer = Computer::new();
    let mut window = computer.window(owner(None, "main"));
    let secret = vec![OsString::from("secret")];
    let start = window
        .apps
        .launch(&launcher(None), "/missing/editor".into(), secret)
        .unwrap();
    let reason = window.started(start).unwrap_err();
    assert!(reason.starts_with("could not start editor: "), "{reason}");
    assert!(!reason.contains("secret"), "{reason}");
    assert_eq!(computer.files(), [] as [PathBuf; 0]);

    // The process itself fails.
    for program in ["/missing/yinz", "true", "false"] {
        let broken = Launcher {
            program: program.into(),
            args: Vec::new(),
        };
        let start = window
            .apps
            .launch(&broken, "editor".into(), vec![])
            .unwrap();
        let reason = window.started(start).unwrap_err();
        let expected = if program.starts_with('/') {
            "start a process for the app's display"
        } else {
            "the process for editor ended before it ran"
        };
        assert!(reason.starts_with(expected), "{reason}");
    }

    // Nor does an app start for a session whose computer is unknown.
    assert!(window.apps.follow(None));
    assert!(window
        .apps
        .launch(&launcher(None), "true".into(), vec![])
        .is_err());
}

#[test]
fn an_app_ends_with_its_killed_process() {
    let computer = Computer::new();
    let mut window = computer.window(owner(None, "main"));
    let app = computer.start(&mut window, "frames");
    kill_process(app.process, Signal::KILL).unwrap();
    window.loses(&app);
    computer.assert_leaves_record(&app, &window);

    // Without a window, the next one removes the sockets, of whatever session it is. Only one of the
    // app's session hears of it.
    let app = computer.start(&mut window, "frames");
    window.close();
    kill_process(app.process, Signal::KILL).unwrap();
    // The app can end first, while the process still has its socket. The next window would leave
    // the files of an app that answers.
    app.ends();
    assert_eq!(computer.files().len(), 3);
    let other = computer.window(owner(Some("host"), "other"));
    wait("the sockets to go", || {
        (computer.files().len() == 1).then_some(())
    });
    let next = computer.window(owner(None, "main"));
    next.loses(&app);
    assert!(!other.has_heard(&Event::Ended(app.id.clone())));
    computer.assert_leaves_record(&app, &next);
}

/// A second window must not think that the app lost its pane while the first one opens it.
#[test]
fn an_app_settles_when_no_window_opens_its_pane() {
    let computer = Computer::new();
    let mut first = computer.window(owner(None, "main"));
    let second = computer.window(owner(None, "main"));
    for leaves in [false, true] {
        let app = computer.start(&mut first, "frames");
        second.finds(&app);
        // The process handles one after the other, so it would have said so before the picture.
        second.shows(&app.id);
        assert!(!second.has_heard(&Event::Settled(app.id.clone())));
        if leaves {
            assert!(first.apps.follow(None));
        } else {
            first.apps.opened(&app.id);
            first.settles(&app);
        }
        second.settles(&app);
        second.apps.close(&app.id);
        second.loses(&app);
        computer.assert_gone(&app);
    }
}

#[test]
fn an_app_belongs_to_one_session_and_follows_its_name() {
    let computer = Computer::new();
    let (here, there) = (owner(None, "main"), owner(Some("host"), "main"));
    let mut first = computer.window(there.clone());
    let other = computer.window(here);
    let app = computer.start(&mut first, "frames");
    first.apps.opened(&app.id);

    let renamed = owner(Some("host"), "renamed");
    first.apps.rename(there.clone(), renamed.clone());
    wait("the new name", || {
        computer.record(&app.id).contains("renamed").then_some(())
    });
    let mut next = computer.window(renamed);
    next.finds(&app);

    // A session that names the app does not lead a window to it.
    let view = View {
        width: 1,
        height: 1,
        focused: true,
    };
    other
        .apps
        .show(BTreeMap::from([(app.id.to_string(), view)]));
    other.apps.close(&app.id);
    let old = computer.window(there);
    old.apps.close(&app.id);
    // Both have handled that once their own apps have ended.
    for mut window in [other, old] {
        let own = computer.start(&mut window, "frames");
        window.apps.close(&own.id);
        window.loses(&own);
        assert!(window.apps.news().all(|news| news.pane != app.id.as_str()));
        assert!(!window.has_heard(&found(&app.id)));
    }
    assert!(runs(app.app));

    // A window that leaves the session has nothing to do with its apps any more.
    assert!(next.apps.follow(None));
    next.apps.close(&app.id);
    first.apps.close(&app.id);
    first.loses(&app);
    assert!(!next.has_heard(&Event::Ended(app.id.clone())));
    computer.assert_gone(&app);
}

#[test]
fn an_app_ends_with_the_desktop() {
    let computer = Computer::new();
    let path = computer.root.path().join("desktop");
    let listener = UnixListener::bind(&path).unwrap();
    let mut window = computer.window(owner(None, "main"));
    let app = computer.start_with(&mut window, "frames", &launcher(Some(&path)));
    let (mut desktop, _) = listener.accept().unwrap();
    std::io::Write::write_all(&mut desktop, &[1; 10_000]).unwrap();
    window.shows(&app.id);
    assert!(runs(app.process), "the desktop only said something");
    drop(desktop);
    window.loses(&app);
    computer.assert_leaves_record(&app, &window);
}

/// The libraries of a window leave its connection to the desktop open for programs that it starts.
#[test]
fn an_app_holds_none_of_its_windows_descriptors() {
    let computer = Computer::new();
    let mut window = computer.window(owner(None, "main"));
    let (mut desktop, connection) = UnixStream::pair().unwrap();
    rustix::io::fcntl_setfd(&connection, rustix::io::FdFlags::empty()).unwrap();
    let app = computer.start(&mut window, "frames");
    drop(connection);
    desktop.set_nonblocking(true).unwrap();
    let end = std::io::Read::read(&mut desktop, &mut [0]);
    assert_eq!(end.expect("the app keeps the connection open"), 0);
    assert!(runs(app.app) && runs(app.process));
    window.apps.close(&app.id);
    window.loses(&app);
    computer.assert_gone(&app);
}
