//! A terminal client that opens local sessions: which saved layout it reads, and which layout a
//! session that it creates gets.
use super::*;
use std::{io::Read, time::Instant};
use yinz_test_support::Watched;

const TIMEOUT: Duration = Duration::from_secs(30);
const PANE_READY: &str = "saved-layout-marker";

/// `yinz` in a terminal of its own, with what it wrote there.
struct Terminal {
    child: std::process::Child,
    screen: Watched<Vec<u8>>,
    capture: Option<std::thread::JoinHandle<()>>,
}
impl Terminal {
    fn start(session: &Session, args: &[&str]) -> Self {
        let size = nix::pty::Winsize {
            ws_row: 24,
            ws_col: 90,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        let pty = nix::pty::openpty(Some(&size), None).unwrap();
        // The server that this client starts must not keep the terminal open.
        for fd in [&pty.master, &pty.slave] {
            use nix::fcntl::{fcntl, FcntlArg, FdFlag};
            fcntl(fd, FcntlArg::F_SETFD(FdFlag::FD_CLOEXEC)).unwrap();
        }
        let slave = fs::File::from(pty.slave);
        let mut master = fs::File::from(pty.master);
        let child = session
            .command()
            .args(args)
            .stdin(slave.try_clone().unwrap())
            .stdout(slave.try_clone().unwrap())
            .stderr(slave)
            .spawn()
            .unwrap();
        let screen = Watched::new(Vec::new());
        let captured = screen.clone();
        let capture = std::thread::spawn(move || {
            let mut buffer = [0; 4096];
            // Reading fails once the client and everything it started closed the terminal.
            while let Ok(count @ 1..) = master.read(&mut buffer) {
                captured.lock().extend_from_slice(&buffer[..count]);
            }
        });
        Self {
            child,
            screen,
            capture: Some(capture),
        }
    }
    /// Wait until the terminal shows any of `expected`, and return it.
    fn wait_for_any<'a>(&self, what: &str, expected: &[&'a str]) -> &'a str {
        self.screen.wait_until_described(
            what,
            TIMEOUT,
            |screen| {
                let screen = String::from_utf8_lossy(screen);
                expected.iter().copied().find(|text| screen.contains(text))
            },
            |screen| format!("terminal: {:?}", String::from_utf8_lossy(screen)),
        )
    }
}
impl Drop for Terminal {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(capture) = self.capture.take() {
            let _ = capture.join();
        }
    }
}

/// A running session that saves nothing itself, so the test decides what is saved under its name.
fn running_session(saved_layout: &str) -> Session {
    let session = Session::in_memory();
    fs::write(
        session.0.path().join("config.kdl"),
        "detachable_panes false\nload_plugins clear-defaults=true\n\
         disable_session_metadata true\nsession_serialization false\n",
    )
    .unwrap();
    let layout = format!(
        "layout {{ pane command=\"/bin/sh\" {{ args \"-c\" \"echo {PANE_READY}; exec cat\"; }}; }}"
    );
    session.success(&[
        "--layout-string",
        &layout,
        "attach",
        "--create-background",
        NAME,
    ]);
    session.wait_for_panes(false);
    write_checkpoint(
        &session.folder(),
        "saved by the test",
        &(saved_layout.into(), Default::default()),
    )
    .unwrap();
    session
}

/// A layout that this build does not accept, as one that was damaged or saved by another build.
const UNREADABLE: &str = "layout {\n    pane size=\"0%\"\n}\n";
const REFUSAL: &str = "Failed to parse resurrection layout file";

#[test]
fn a_running_session_can_be_attached_to_whatever_is_saved_under_its_name() {
    let session = running_session(UNREADABLE);
    for args in [&["attach", NAME][..], &["attach", "--create", NAME]] {
        let terminal = Terminal::start(&session, args);
        assert_eq!(
            terminal.wait_for_any(
                "the client to attach",
                &[PANE_READY, REFUSAL, "already exists"]
            ),
            PANE_READY,
            "{args:?} should use the running session without trying to create or restore it"
        );
    }

    // Without the running session, the saved layout is all there is.
    session.success(&["kill-session", NAME]);
    let restored = session.run(&["attach", NAME]);
    assert_eq!(restored.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&restored.stderr).contains(REFUSAL));
}

#[test]
fn a_running_session_can_be_attached_to_while_its_checkpoint_is_being_written() {
    let session = running_session("layout {}");
    let writer = fs::File::open(session.folder().join(".checkpoint.lock")).unwrap();
    writer.lock().unwrap();
    let terminal = Terminal::start(&session, &["attach", NAME]);
    terminal.wait_for_any(
        "the client to attach while the saved copy of its session is locked",
        &[PANE_READY],
    );
}

#[test]
fn a_session_can_be_created_while_the_checkpoint_of_another_is_being_written() {
    let session = running_session("layout {}");
    let writer = fs::File::open(session.folder().join(".checkpoint.lock")).unwrap();
    writer.lock().unwrap();
    let mut creation = session
        .command()
        .args(["attach", "--create-background", "another"])
        .spawn()
        .unwrap();
    let deadline = Instant::now() + TIMEOUT;
    let created = loop {
        match creation.try_wait().unwrap() {
            None if Instant::now() < deadline => {
                std::thread::park_timeout(Duration::from_millis(10));
            },
            status => break status,
        }
    };
    if created.is_none() {
        creation.kill().unwrap();
        creation.wait().unwrap();
    }
    drop(writer);
    assert!(
        created.is_some_and(|status| status.success()),
        "creating a session while another is being saved: {created:?} after {TIMEOUT:?}"
    );
}

#[test]
fn the_layout_a_client_was_started_with_is_not_applied_to_sessions_it_switches_to() {
    let session = Session::in_memory();
    let root = session.0.path();
    let runs = root.join("runs");
    let start_layout = root.join("start.kdl");
    fs::write(
        &start_layout,
        format!(
            "layout {{ tab name=\"from-start-layout\" {{ pane command=\"/bin/sh\" {{ \
             args \"-c\" \"echo run >> '{}'; echo {PANE_READY}; exec cat\"; }}; }}; }}",
            runs.display()
        ),
    )
    .unwrap();
    let client = Terminal::start(
        &session,
        &[
            "--new-session-with-layout",
            start_layout.to_str().unwrap(),
            "--session",
            NAME,
        ],
    );
    client.wait_for_any("the first session", &[PANE_READY]);
    let tabs = |name: &str| -> Vec<String> {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            let out = session
                .command()
                .args(["--session", name, "action", "query-tab-names"])
                .output()
                .unwrap();
            if out.status.success() && !out.stdout.is_empty() {
                let names = String::from_utf8_lossy(&out.stdout);
                return names.lines().map(str::to_owned).collect();
            }
            assert!(
                Instant::now() < deadline,
                "session {name:?} did not open its tabs; terminal: {:?}",
                String::from_utf8_lossy(&client.screen.lock())
            );
        }
    };
    assert_eq!(tabs(NAME), ["from-start-layout"]);

    // A layout that comes with the switch is used.
    session.success(&[
        "--session",
        NAME,
        "action",
        "switch-session",
        "chosen",
        "--layout-string",
        "layout { tab name=\"from-switch\" { pane; }; }",
    ]);
    assert_eq!(tabs("chosen"), ["from-switch"]);

    // Without one, the session gets the default layout.
    session.success(&["--session", "chosen", "action", "switch-session", "plain"]);
    let plain = tabs("plain");
    assert!(
        !plain.iter().any(|name| name == "from-start-layout"),
        "a session created by switching got the layout of the first one: {plain:?}"
    );
    assert_eq!(fs::read_to_string(&runs).unwrap(), "run\n");
}
