use super::*;
use nix::fcntl::{fcntl, FcntlArg, FdFlag, OFlag};
use prost::Message;
use std::io::Read;
use std::os::unix::net::UnixListener;
use std::time::SystemTime;
use yinz_ipc::{
    client_server_contract::client_server_contract as wire,
    ipc::{ClientToServerMsg, ExitReason, ServerToClientMsg},
};
use yinz_runtime::session_checkpoint::{write_checkpoint, SessionCheckpoint};

fn socket_directory(fixture: &NativeFixture) -> PathBuf {
    fixture
        .fixture
        .socket_dir()
        .join(&*yinz_runtime::consts::CLIENT_SERVER_CONTRACT_DIR)
}

pub(super) fn inventory(fixture: &NativeFixture) -> Vec<String> {
    let output = fixture
        .command()
        .args(["list-sessions", "--short"])
        .output()
        .unwrap();
    if !output.status.success() {
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert_eq!(output.stderr, b"No active yinz sessions found.\n");
    }
    String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect()
}

/// Repeat an indexed command until its own discovery sweep heard from every server.
///
/// A server that misses the 500 ms liveness deadline has no index and is listed after the
/// sessions that answered. A stalled host can therefore change what any single command lists or
/// selects, and waiting beforehand cannot rule that out. `sweep` returns `Err` only with evidence
/// that this command missed a server. Assert the order or selection on the value returned here,
/// so that a wrong answer from a complete sweep still fails at once.
fn with_every_server_responding<T>(mut sweep: impl FnMut() -> Result<T, String>) -> T {
    let deadline = Instant::now() + yinz_test_support::default_timeout();
    loop {
        match sweep() {
            Ok(value) => return value,
            Err(missed) => assert!(
                Instant::now() < deadline,
                "timed out waiting for every server to respond: {missed}"
            ),
        }
    }
}

/// The default list's order, with every listed server responding.
fn index_order(fixture: &NativeFixture) -> Vec<String> {
    with_every_server_responding(|| {
        let output = fixture
            .command()
            .args(["list-sessions", "--no-formatting"])
            .output()
            .unwrap();
        let listing = String::from_utf8(output.stdout).unwrap();
        if listing.contains("(UNRESPONSIVE") {
            return Err(listing);
        }
        Ok(listing
            .lines()
            .map(|line| line.split(" [Created ").next().unwrap().to_owned())
            .collect())
    })
}

fn wait_for_clock(time: SystemTime) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while SystemTime::now() <= time {
        assert!(
            Instant::now() < deadline,
            "test clock did not reach {time:?}"
        );
        std::thread::park_timeout(Duration::from_millis(10));
    }
}

fn set_socket_mtime(socket: &Path, time: SystemTime) {
    use nix::sys::stat::{utimensat, UtimensatFlags};
    use nix::sys::time::TimeSpec;
    let elapsed = time.duration_since(SystemTime::UNIX_EPOCH).unwrap();
    let stamp = TimeSpec::new(
        elapsed.as_secs().try_into().unwrap(),
        elapsed.subsec_nanos().into(),
    );
    let dir = fs::File::open(socket.parent().unwrap()).unwrap();
    utimensat(
        dir,
        socket.file_name().unwrap(),
        &stamp,
        &stamp,
        UtimensatFlags::NoFollowSymlink,
    )
    .unwrap();
    assert_eq!(fs::metadata(socket).unwrap().modified().unwrap(), time);
}

fn start_named(fixture: &NativeFixture, name: &str, marker: &str) {
    fs::write(&fixture.layout, format!(
        r#"layout {{ pane command="/bin/sh" {{ args "-c" "stty -echo; printf {marker}; exec /bin/sh"; }}; }}"#
    )).unwrap();
    let capture = fixture.fixture.path().join(format!("{name}.frames"));
    fixture.capture_until(
        name,
        &mut fixture.headless_terminal(name, true, &capture),
        &capture,
        marker,
        |recording| recording.grid_and_marker(marker).is_some(),
    );
}

#[test]
fn native_headless_index_uses_the_default_list_and_ansi_attachment_order() {
    let fixture = NativeFixture::new();
    let sockets = socket_directory(&fixture);
    let (alpha, beta) = (sockets.join("alpha"), sockets.join("beta"));
    start_named(&fixture, "alpha", "chosen-alpha");
    let alpha_birth = fs::metadata(&alpha).unwrap().created().ok();
    if let Some(birth) = alpha_birth {
        wait_for_clock(birth + Duration::from_millis(1250));
    }
    start_named(&fixture, "beta", "other-beta");
    let beta_birth = fs::metadata(&beta).unwrap().created().ok();
    let seconds = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let base = SystemTime::UNIX_EPOCH + Duration::from_secs(seconds + 1);
    let beta_time = base + Duration::from_millis(125);
    let alpha_time = base + Duration::from_millis(625);
    wait_for_clock(alpha_time);
    set_socket_mtime(&beta, beta_time);
    set_socket_mtime(&alpha, alpha_time);
    if let (Some(alpha_birth), Some(beta_birth)) = (alpha_birth, beta_birth) {
        assert!(beta_birth.duration_since(alpha_birth).unwrap() > Duration::from_secs(1));
        assert_eq!(
            fs::metadata(&alpha).unwrap().created().unwrap(),
            alpha_birth
        );
        assert_eq!(fs::metadata(&beta).unwrap().created().unwrap(), beta_birth);
    }

    assert_eq!(index_order(&fixture), ["beta", "alpha"]);
    let listing = with_every_server_responding(|| {
        let output = fixture
            .command()
            .args(["attach", "--index", "2"])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        let listing = String::from_utf8(output.stdout.clone()).unwrap();
        // One heading, then one row for each server that responded.
        if listing.lines().count() < 3 {
            return Err(format!("{output:?}"));
        }
        Ok(listing)
    });
    assert_eq!(
        listing,
        "No session indexed by 2 found. The following sessions are active:\n0: beta\n1: alpha\n"
    );
    let capture = fixture.fixture.path().join("indexed.frames");
    let mut command = fixture.command();
    command
        .args([
            "terminal",
            "--headless",
            "--index",
            "1",
            "--duration-secs",
            "30",
            "--record",
        ])
        .arg(&capture)
        .arg("--working-directory")
        .arg(fixture.fixture.path().join("removed-project"));
    let stderr = fixture.fixture.path().join("indexed.stderr");
    // Both attachments below select the last index, so a missed server leaves nothing at that
    // index. At an earlier one, the command would attach to the wrong session instead.
    let recording = with_every_server_responding(|| {
        fixture
            .try_capture_until(
                "alpha",
                command.stderr(fs::File::create(&stderr).unwrap()),
                &capture,
                "indexed alpha repaint",
                |recording| recording.grid_and_marker("chosen-alpha").is_some(),
            )
            .map_err(|status| {
                let stderr = fs::read_to_string(&stderr).unwrap();
                assert!(
                    stderr.contains("No local session at index 1."),
                    "native client exited with {status}: {stderr}"
                );
                stderr
            })
    });
    assert!(recording.grid_and_marker("chosen-alpha").is_some());
    assert!(recording.grid_and_marker("other-beta").is_none());
    assert_eq!(index_order(&fixture), ["beta", "alpha"]);

    let beta_time = alpha_time + Duration::from_nanos(1);
    set_socket_mtime(&beta, beta_time);
    assert_eq!(index_order(&fixture), ["alpha", "beta"]);
    let (child, _master) = with_every_server_responding(|| {
        let mut command = fixture.command();
        let (mut child, mut master) = ansi_client(command.args(["attach", "--index", "1"]));
        match try_wait_for_ansi_marker(&mut child, &mut master, "other-beta") {
            Ok(()) => Ok((child, master)),
            Err((status, screen)) => {
                assert!(
                    screen.contains("No session indexed by 1 found.")
                        || screen.contains("No active yinz sessions found."),
                    "ANSI client exited with {status}: {screen}"
                );
                Err(screen)
            },
        }
    });
    fixture.action("beta", &["detach"]);
    assert_success(child.wait_with_output().unwrap());
    assert_eq!(index_order(&fixture), ["alpha", "beta"]);
    // Attaching and detaching leave both sort keys alone.
    for (socket, time) in [(&alpha, alpha_time), (&beta, beta_time)] {
        assert_eq!(fs::metadata(socket).unwrap().modified().unwrap(), time);
    }
}

#[test]
fn native_headless_index_reports_count_or_discovery_error_and_refuses_top_level_name() {
    let fixture = NativeFixture::new();
    let empty = fixture.failure_without_tty(&["--index", "0"], "empty");
    assert!(
        empty.contains("index 0") && empty.contains("Responding sessions: 0"),
        "{empty}"
    );
    assert!(inventory(&fixture).is_empty());
    start_named(&fixture, "alpha", CONTENT);
    let invalid = with_every_server_responding(|| {
        let stderr = fixture.failure_without_tty(&["--index", "1"], "invalid");
        if stderr.contains("Responding sessions: 0") {
            return Err(stderr);
        }
        Ok(stderr)
    });
    assert!(
        invalid.contains("index 1") && invalid.contains("Responding sessions: 1"),
        "{invalid}"
    );
    assert_eq!(inventory(&fixture), ["alpha"]);

    let bad_root = fixture.fixture.path().join("not-a-directory");
    fs::write(&bad_root, "").unwrap();
    for (top_level, expected) in [
        (&[][..], "Failed to list existing Yinz sessions"),
        (
            &["--session", "alpha"][..],
            "--index cannot be used with --session",
        ),
    ] {
        let output = fixture
            .command()
            .env("YINZ_SOCKET_DIR", &bad_root)
            .args(top_level)
            .args(["terminal", "--index", "0", "--headless"])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(stderr.contains(expected), "{stderr}");
        if top_level.is_empty() {
            assert!(stderr.contains(bad_root.to_str().unwrap()), "{stderr}");
        }
        assert!(!stderr.contains("Responding sessions:"), "{stderr}");
    }
}

fn seed_checkpoint(fixture: &NativeFixture, name: &str) -> PathBuf {
    let directory = fixture
        .cache
        .join(&*yinz_runtime::consts::CLIENT_SERVER_CONTRACT_DIR)
        .join("session_info")
        .join(name);
    let info = yinz_types::data::SessionInfo {
        name: name.into(),
        ..Default::default()
    };
    write_checkpoint(
        &directory,
        &yinz_session::metadata::session_info::to_string(&info).unwrap(),
        &(r#"layout { pane command="/bin/sh" start_suspended=false { args "-c" "printf resurrected-marker; exec /bin/sh"; }; }"#.into(),
            Default::default()),
    ).unwrap();
    directory
}

fn checkpoint_bytes(directory: &Path) -> (Vec<u8>, Vec<u8>) {
    let checkpoint = SessionCheckpoint::read(directory).unwrap();
    (
        fs::read(checkpoint.layout_path()).unwrap(),
        fs::read(checkpoint.metadata_path()).unwrap(),
    )
}

#[test]
fn native_headless_index_never_resurrects_a_disappearing_responder() {
    let fixture = NativeFixture::new();
    let name = "vanished";
    let directory = seed_checkpoint(&fixture, name);
    let saved = checkpoint_bytes(&directory);
    let sockets = socket_directory(&fixture);
    fs::create_dir_all(&sockets).unwrap();
    let path = sockets.join(name);
    let listener = UnixListener::bind(&path).unwrap();
    let alternate_path = sockets.join("alternate");
    let alternate = UnixListener::bind(&alternate_path).unwrap();
    let alternate_mtime = fs::metadata(&alternate_path).unwrap().modified().unwrap();
    set_socket_mtime(&path, alternate_mtime - Duration::from_secs(1));
    let capture = fixture.fixture.path().join("vanished.frames");
    let child = GuardedChild::spawn(
        fixture
            .command()
            .args([
                "terminal",
                "--index",
                "0",
                "--headless",
                "--duration-secs",
                "25",
                "--record",
            ])
            .arg(&capture),
    );
    let mut alternate_probe = negotiation::accept_scripted(&alternate);
    assert_eq!(
        negotiation::client_message(&negotiation::read_packet(&mut alternate_probe)),
        ClientToServerMsg::ConnStatus
    );
    negotiation::write_packet(&mut alternate_probe, &negotiation::advertisement(Some(1)));
    drop(alternate_probe);

    let mut probe = negotiation::accept_scripted(&listener);
    assert_eq!(
        negotiation::client_message(&negotiation::read_packet(&mut probe)),
        ClientToServerMsg::ConnStatus
    );
    fs::remove_file(&path).unwrap();
    negotiation::write_packet(&mut probe, &negotiation::advertisement(Some(1)));
    drop(probe);
    let output = child.wait_with_output().unwrap();
    // The alternate answered discovery and would now rank first on a rescan.
    // A retry or attachment by the exited client would already be queued here.
    alternate.set_nonblocking(true).unwrap();
    let error = alternate
        .accept()
        .expect_err("indexed client connected to the alternate after discovery");
    assert_eq!(error.kind(), std::io::ErrorKind::WouldBlock);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let stderr = String::from_utf8(output.stderr).unwrap();
    for expected in [name, "could not connect", "yinz list-sessions"] {
        assert!(stderr.contains(expected), "{stderr}");
    }
    assert!(!capture.exists());
    assert!(!path.exists());
    drop(alternate);
    fs::remove_file(&alternate_path).unwrap();
    assert!(inventory(&fixture).is_empty());
    assert_eq!(checkpoint_bytes(&directory), saved);

    // The exact saved checkpoint can start a normal named attachment.
    let capture = fixture.fixture.path().join("named-control.frames");
    let recording = fixture.capture_until(
        name,
        fixture
            .headless_terminal(name, false, &capture)
            .arg("--duration-secs")
            .arg("30"),
        &capture,
        "named resurrection repaint",
        |recording| recording.grid_and_marker("resurrected-marker").is_some(),
    );
    assert!(recording.grid_and_marker("resurrected-marker").is_some());
}

#[test]
fn native_headless_index_reports_normal_exit_after_attach_before_repaint() {
    let fixture = NativeFixture::new();
    let name = "selected";
    let sockets = socket_directory(&fixture);
    fs::create_dir_all(&sockets).unwrap();
    let listener = UnixListener::bind(sockets.join(name)).unwrap();
    let capture = fixture.fixture.path().join("early-exit.frames");
    let child = GuardedChild::spawn(
        fixture
            .command()
            .args([
                "terminal",
                "--index",
                "0",
                "--headless",
                "--duration-secs",
                "25",
                "--record",
            ])
            .arg(&capture),
    );
    let mut peer = negotiation::accept_scripted_attachment(&listener);
    let exit = wire::ServerToClientMsg::from(ServerToClientMsg::Exit {
        exit_reason: ExitReason::Normal,
    });
    negotiation::write_packet(&mut peer, &exit.encode_to_vec());
    drop(peer);

    let output = child.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let stderr = String::from_utf8(output.stderr).unwrap();
    for expected in [
        "Indexed attachment to session \"selected\" failed",
        "yinz list-sessions",
        "Attachment ended before the first repaint",
    ] {
        assert!(stderr.contains(expected), "{stderr}");
    }
    assert!(!capture.exists());
}

pub(super) fn ansi_client(command: &mut Command) -> (GuardedChild, fs::File) {
    let pty = nix::pty::openpty(
        Some(&nix::pty::Winsize {
            ws_row: 40,
            ws_col: 120,
            ws_xpixel: 0,
            ws_ypixel: 0,
        }),
        None,
    )
    .unwrap();
    for fd in [&pty.master, &pty.slave] {
        fcntl(fd, FcntlArg::F_SETFD(FdFlag::FD_CLOEXEC)).unwrap();
    }
    let slave = fs::File::from(pty.slave);
    let child = GuardedChild::spawn(
        command
            .stdin(slave.try_clone().unwrap())
            .stdout(slave.try_clone().unwrap())
            .stderr(slave),
    );
    // Release the parent's slave descriptors so the child owns the terminal lifetime.
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let master = fs::File::from(pty.master);
    fcntl(&master, FcntlArg::F_SETFL(OFlag::O_NONBLOCK)).unwrap();
    (child, master)
}

fn wait_for_ansi_marker(child: &mut GuardedChild, master: &mut fs::File, marker: &str) {
    try_wait_for_ansi_marker(child, master, marker).unwrap_or_else(|(status, screen)| {
        panic!("ANSI client exited with {status} before {marker}: {screen}")
    });
}

/// [`wait_for_ansi_marker`], returning the status and output of a client that exits first.
fn try_wait_for_ansi_marker(
    child: &mut GuardedChild,
    master: &mut fs::File,
    marker: &str,
) -> Result<(), (ExitStatus, String)> {
    let mut screen = Vec::new();
    let mut read = |screen: &mut Vec<u8>| {
        let mut bytes = [0; 4096];
        match master.read(&mut bytes) {
            Ok(count) => {
                screen.extend_from_slice(&bytes[..count]);
                count > 0
            },
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
                ) =>
            {
                false
            },
            // Linux reports the closed side of an exited client's terminal this way.
            Err(error) if error.raw_os_error() == Some(nix::libc::EIO) => false,
            Err(error) => panic!(
                "read fixture client's terminal: {error}, {}",
                String::from_utf8_lossy(screen)
            ),
        }
    };
    try_while_running(
        child.child(),
        marker,
        yinz_test_support::default_timeout(),
        || {
            read(&mut screen);
            String::from_utf8_lossy(&screen)
                .contains(marker)
                .then_some(())
        },
    )
    .map_err(|status| {
        while read(&mut screen) {}
        (status, String::from_utf8_lossy(&screen).into_owned())
    })
}

#[test]
fn ansi_index_create_fallback_preserves_responders_and_creates_one_session() {
    for detached in [false, true] {
        for existing in [false, true] {
            let fixture = NativeFixture::new();
            if existing {
                start_named(&fixture, "original", CONTENT);
            }
            let mut command = fixture.command();
            command
                .arg("--layout")
                .arg(&fixture.layout)
                .args(["attach", "--index", "9"])
                .arg(if detached {
                    "--create-background"
                } else {
                    "--create"
                });
            let (mut child, mut terminal) = ansi_client(&mut command);
            if !detached {
                wait_for_ansi_marker(&mut child, &mut terminal, CONTENT);
                let sessions = inventory(&fixture);
                let created = sessions
                    .iter()
                    .find(|name| name.as_str() != "original")
                    .unwrap();
                fixture.action(created, &["detach"]);
            }
            assert_success(child.wait_with_output().unwrap());
            let sessions = inventory(&fixture);
            assert_eq!(sessions.len(), if existing { 2 } else { 1 });
            assert_eq!(sessions.iter().any(|name| name == "original"), existing);
            for session in sessions {
                fixture.action(&session, &["list-panes"]);
            }
        }
    }
}
