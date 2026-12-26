use super::*;
use nix::{
    errno::Errno,
    sys::{
        signal::{killpg, Signal},
        wait::{waitpid, WaitPidFlag, WaitStatus},
    },
    unistd::Pid,
};
use std::{
    io::{Read, Write},
    os::unix::{
        net::{UnixListener, UnixStream},
        process::CommandExt,
    },
    process::Stdio,
    sync::Mutex,
};

const TEST: &str =
    "remote_sessions::forward_child_tests::a_child_other_than_ssh_gets_the_same_ownership_and_cleanup";
const ROLE: &str = "YINZ_TEST_CHILD_ROLE";
const ROOT: &str = "YINZ_TEST_CHILD_ROOT";
const SOCKET: &str = "YINZ_TEST_CHILD_SOCKET";
const REPORT: &str = "tunnel child reporting";
const CLEAN: &str = "every child reaped and socket removed";
const CLOSED: &str = "tunnel closed";

/// Every child the owner started, checked after the production exit cleanup.
static CHILDREN: Mutex<Vec<(Pid, PathBuf)>> = Mutex::new(Vec::new());

fn reaped(pid: Pid) -> bool {
    waitpid(pid, Some(WaitPidFlag::WNOHANG)) == Err(Errno::ECHILD)
}

fn alive(pid: Pid) -> bool {
    waitpid(pid, Some(WaitPidFlag::WNOHANG)) == Ok(WaitStatus::StillAlive)
}

extern "C" fn check_cleanup() {
    let children = CHILDREN.lock().unwrap_or_else(|error| error.into_inner());
    if !children.is_empty()
        && children
            .iter()
            .all(|(pid, socket)| reaped(*pid) && !socket.exists())
    {
        println!("{CLEAN}");
    }
}

/// Re-run this test in `role`.
fn role_command(role: &str, root: &Path) -> Command {
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args(["--exact", TEST, "--nocapture"])
        .env(ROLE, role)
        .env(ROOT, root);
    command
}

/// Serve the assigned socket until killed, as a tunnel process would.
fn serve(root: &Path) {
    let listener = UnixListener::bind(std::env::var_os(SOCKET).unwrap()).unwrap();
    // Written before reporting in, so the owner can collect it as soon as it sees the report.
    eprintln!("{REPORT}");
    let mut control = UnixStream::connect(root.join("control")).unwrap();
    control
        .write_all(&std::process::id().to_ne_bytes())
        .unwrap();
    drop(control);
    let mut held = Vec::new();
    loop {
        held.push(listener.accept().unwrap());
    }
}

/// A tunnel's child, which ends by itself when its input does.
fn tunnel(root: &Path) {
    let mut input = std::io::stdin().lines();
    assert_eq!(input.next().unwrap().unwrap(), "identity");
    let _listener = UnixListener::bind(std::env::var_os(SOCKET).unwrap()).unwrap();
    let mut control = UnixStream::connect(root.join("control")).unwrap();
    control
        .write_all(&std::process::id().to_ne_bytes())
        .unwrap();
    drop(control);
    assert!(input.next().is_none());
    std::fs::write(root.join(CLOSED), "").unwrap();
}

fn own_children(root: &Path) -> ! {
    // atexit runs in reverse registration order, after the production cleanup callback.
    assert_eq!(unsafe { nix::libc::atexit(check_cleanup) }, 0);
    let control = UnixListener::bind(root.join("control")).unwrap();
    // Each child binds its socket before connecting here, so this waits for readiness.
    let ready = |socket: &Path| {
        let mut pid = [0; 4];
        control.accept().unwrap().0.read_exact(&mut pid).unwrap();
        let pid = Pid::from_raw(u32::from_ne_bytes(pid) as i32);
        assert!(alive(pid), "the reporting process is not the owned child");
        CHILDREN.lock().unwrap().push((pid, socket.to_owned()));
        pid
    };
    let start = |name: &str| {
        let socket = root.join(name);
        let mut command = role_command("child", root);
        command.env(SOCKET, &socket);
        let forward = HostForward::spawn_child("host", command, &socket).unwrap();
        let pid = ready(&socket);
        (forward, pid, socket)
    };
    let prepare = |name: &str| {
        let (forward, pid, socket) = start(name);
        let prepared = PreparedRemote::owning("host", SessionName::new(name), forward, None);
        assert_eq!(prepared.socket(), socket);
        drop(prepared.connect().unwrap());
        (prepared, pid, socket)
    };

    // A prepared attachment owns its child apart from every other attachment.
    let (dropped, dropped_pid, dropped_socket) = prepare("dropped");
    let (live, live_pid, live_socket) = prepare("live");
    drop(dropped);
    assert!(reaped(dropped_pid) && !dropped_socket.exists());
    let (released, released_pid, released_socket) = prepare("released");
    let report = released.release();
    assert!(report.contains(REPORT), "{report:?}");
    assert!(reaped(released_pid) && !released_socket.exists());

    // So does the terminal client's slot.
    let (forward, replaced_pid, replaced_socket) = start("slot-replaced");
    set_forward(Some(forward));
    let (forward, slot_pid, slot_socket) = start("slot-released");
    set_forward(Some(forward));
    assert!(reaped(replaced_pid) && !replaced_socket.exists());
    assert!(alive(slot_pid) && slot_socket.exists());
    let report = release_forward();
    assert!(report.contains(REPORT), "{report:?}");
    assert!(reaped(slot_pid) && !slot_socket.exists());

    assert!(alive(live_pid) && live_socket.exists());
    drop(live.connect().unwrap());

    let socket = root.join("tunnel");
    let mut command = role_command("tunnel", root);
    command.env(SOCKET, &socket);
    let deadline = std::time::Instant::now() + yinz_test_support::default_timeout();
    // The first line is the test harness's own.
    let (forward, _) =
        HostForward::start_tunnel("host", command, &socket, "identity", None, deadline).unwrap();
    ready(&socket);
    let _tunnel = PreparedRemote::owning(
        "host",
        SessionName::new("tunnel"),
        forward,
        Some(yinz_tunnel::contact_lost_after(500)),
    );

    // Exiting skips destructors, so only the exit cleanup can release these three.
    let (forward, slot_pid, slot_socket) = start("slot-live");
    set_forward(Some(forward));
    assert!(alive(slot_pid) && slot_socket.exists());
    std::process::exit(23);
}

#[test]
fn a_child_other_than_ssh_gets_the_same_ownership_and_cleanup() {
    if let Ok(role) = std::env::var(ROLE) {
        let root = PathBuf::from(std::env::var_os(ROOT).unwrap());
        match role.as_str() {
            "child" => return serve(&root),
            "tunnel" => return tunnel(&root),
            "owner" => own_children(&root),
            role => panic!("unknown test role {role:?}"),
        }
    }

    struct Group(Pid);
    impl Drop for Group {
        fn drop(&mut self) {
            let _ = killpg(self.0, Signal::SIGKILL);
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let unrelated = dir.path().join("unrelated");
    let _listener = UnixListener::bind(&unrelated).unwrap();
    let owner = role_command("owner", dir.path())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn()
        .unwrap();
    let _group = Group(Pid::from_raw(owner.id() as i32));
    let finished = yinz_test_support::Watched::new(None);
    let observed = finished.clone();
    let waiter = std::thread::spawn(move || {
        *observed.lock() = Some(owner.wait_with_output().unwrap());
    });
    finished.wait_until(
        "the owner to exit and release every child",
        yinz_test_support::default_timeout(),
        |output| output.as_ref().map(|_| ()),
    );
    waiter.join().unwrap();
    let output = finished.lock().take().unwrap();
    assert_eq!(output.status.code(), Some(23), "{output:?}");
    assert!(
        String::from_utf8_lossy(&output.stdout).contains(CLEAN),
        "{output:?}"
    );
    assert!(unrelated.exists());
    assert!(
        dir.path().join(CLOSED).exists(),
        "the tunnel was killed before it could close"
    );
}
