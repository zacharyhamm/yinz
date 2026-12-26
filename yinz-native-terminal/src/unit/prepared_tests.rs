//! `run_prepared` owns its forward for exactly the attachment's lifetime. The forward is served
//! by this test binary, re-executed as the `ssh` on the prepared environment's `PATH` or as the
//! helper of a tunnel.
use std::{
    io::{BufRead, BufReader, Write},
    os::unix::net::{UnixListener, UnixStream},
    path::{Path, PathBuf},
    sync::mpsc::{channel, Receiver, Sender},
    time::{Duration, Instant},
};
use yinz_client::remote_sessions::PreparedRemote;
use yinz_ipc::ipc::{ClientToServerMsg, IpcReceiverWithContext, IpcRecv};
use yinz_test_support::{default_timeout, write_warm_script, Watched};
use yinz_types::input::native_terminal::QuicKeepAlive;

const ROLE: &str = "YINZ_TEST_PREPARED_ROLE";
const SOCKET: &str = "YINZ_TEST_PREPARED_SOCKET";
const CONTROL: &str = "YINZ_TEST_PREPARED_CONTROL";
const PEER: &str = "YINZ_TEST_PREPARED_PEER";

/// How the stub forward behaves after its readiness connection.
#[derive(Clone, Copy)]
pub(crate) enum Mode {
    /// Accept one attachment, report it, and drop it when told to `close`.
    Serve,
    /// Unlink the socket and stop listening, so no attachment can connect.
    Unlink,
    /// Relay one attachment to the test's peer socket, see [`Fixture::accept_peer`], until
    /// either side closes or the forward is killed.
    Relay,
    /// The same as a tunnel's helper: it reports `ready`, then each line that
    /// [`Fixture::tell`] gives it, until that is `exit` or its stdin ends.
    Tunnel,
    /// Like `Tunnel`, with the native window's default keep-alive.
    DefaultTunnel,
}

impl Mode {
    fn as_str(self) -> &'static str {
        match self {
            Mode::Serve => "serve",
            Mode::Unlink => "unlink",
            Mode::Relay => "relay",
            Mode::Tunnel | Mode::DefaultTunnel => "tunnel",
        }
    }
}

/// The connection to the test, and the lines that it sends. This process ends with the connection,
/// which outlives every fixture. Without it a test that is killed would leave this process behind.
fn control() -> (UnixStream, Receiver<String>) {
    let control = UnixStream::connect(std::env::var_os(CONTROL).unwrap()).unwrap();
    let received = control.try_clone().unwrap();
    let (send, lines) = channel();
    std::thread::spawn(move || {
        for line in BufReader::new(received).lines().map_while(Result::ok) {
            let _ = send.send(line);
        }
        std::process::exit(0);
    });
    (control, lines)
}

/// Pass one attachment on to the test's peer socket. `relayed` is dropped once the window has closed
/// its end and all that it wrote has been passed on.
fn relay_attachment(listener: &UnixListener, control: &mut UnixStream, relayed: Sender<()>) {
    let (stream, _) = listener.accept().unwrap();
    let peer = UnixStream::connect(std::env::var_os(PEER).unwrap()).unwrap();
    writeln!(control, "relaying").unwrap();
    let pipe = |mut from: UnixStream, mut to: UnixStream, relayed: Option<Sender<()>>| {
        move || {
            let _ = std::io::copy(&mut from, &mut to);
            let _ = to.shutdown(std::net::Shutdown::Write);
            drop(relayed);
        }
    };
    std::thread::spawn(pipe(
        stream.try_clone().unwrap(),
        peer.try_clone().unwrap(),
        Some(relayed),
    ));
    std::thread::spawn(pipe(peer, stream, None));
}

/// Serve as a tunnel's helper. The harness prints to stdout itself, so the script that started
/// this process made the owner's pipe descriptor 3.
fn stub_helper(listener: &UnixListener) -> ! {
    let (mut control, lines) = control();
    let mut statuses = std::fs::OpenOptions::new()
        .write(true)
        .open("/dev/fd/3")
        .unwrap();
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    };
    let mut notice = control.try_clone().unwrap();
    let mut ack = control.try_clone().unwrap();
    let stall = Arc::new(AtomicBool::new(false));
    let stalled = stall.clone();
    let (release, finish) = channel();
    let (relayed, all_relayed) = channel();
    std::thread::spawn(move || {
        let _ = std::io::copy(&mut std::io::stdin(), &mut std::io::sink());
        if stalled.load(Ordering::Acquire) {
            let _ = writeln!(notice, "eof");
            let _ = finish.recv_timeout(Duration::from_secs(10));
        }
        // The window's last message can still be on its way to the peer. The owner kills a helper
        // that takes longer than `TUNNEL_CLOSE_LIMIT`.
        let _ = all_relayed.recv_timeout(Duration::from_secs(1));
        std::process::exit(0);
    });
    writeln!(statuses, "ready").unwrap();
    relay_attachment(listener, &mut control, relayed);
    for line in lines {
        if line == "stall" {
            stall.store(true, Ordering::Release);
            writeln!(ack, "stalled").unwrap();
            continue;
        }
        if line == "finish" {
            writeln!(ack, "finishing").unwrap();
            let _ = release.send(());
            continue;
        }
        if line == "exit" {
            eprintln!("Error: Lost the connection: timed out");
            std::process::exit(1);
        }
        let line = if line == "contact-restored" {
            yinz_client::remote_sessions::TunnelReport::restoration_line(
                std::time::SystemTime::now(),
            )
        } else {
            line
        };
        writeln!(statuses, "{line}").unwrap();
    }
    // The test is over, and this process ends with it.
    loop {
        std::thread::park();
    }
}

/// Serve the forward when this process is the stub `ssh` or helper; true when it was.
pub(crate) fn stub_ssh() -> bool {
    let Ok(role) = std::env::var(ROLE) else {
        return false;
    };
    let socket = PathBuf::from(std::env::var_os(SOCKET).unwrap());
    std::fs::write(socket.with_extension("pid"), std::process::id().to_string()).unwrap();
    let listener = UnixListener::bind(&socket).unwrap();
    if role == Mode::Tunnel.as_str() {
        stub_helper(&listener);
    }
    let (mut control, lines) = control();
    // `HostForward::start_until`'s readiness check.
    drop(listener.accept().unwrap());
    if role == Mode::Unlink.as_str() {
        std::fs::remove_file(&socket).unwrap();
        drop(listener);
        writeln!(control, "unlinked").unwrap();
    } else if role == Mode::Relay.as_str() {
        relay_attachment(&listener, &mut control, channel().0);
    } else {
        let (stream, _) = listener.accept().unwrap();
        let stream = interprocess::os::unix::uds_local_socket::Stream::from(stream);
        let mut receiver = IpcReceiverWithContext::<ClientToServerMsg>::new(stream.into());
        let IpcRecv::Msg(ClientToServerMsg::AttachClient { cli_assets, .. }, _) =
            receiver.recv_client_msg()
        else {
            panic!("the attachment did not open with AttachClient");
        };
        let size = cli_assets.terminal_window_size;
        writeln!(control, "opened {}x{}", size.cols, size.rows).unwrap();
        writeln!(control, "attached").unwrap();
        assert_eq!(lines.recv().unwrap(), "close");
        drop(receiver);
    }
    // Held until the owner kills it, or is gone itself.
    loop {
        std::thread::park();
    }
}

#[derive(Default)]
struct Control {
    writer: Option<UnixStream>,
    lines: Vec<String>,
}

/// A prepared attachment over a stub forward in `mode`, with its control channel and pid.
pub(crate) struct Fixture {
    _dir: tempfile::TempDir,
    socket: PathBuf,
    control: Watched<Control>,
    pid: libc::pid_t,
    /// Where a [`Mode::Relay`] or [`Mode::Tunnel`] forward delivers its attachment.
    peer: UnixListener,
}

impl Fixture {
    pub(crate) fn start(test: &str, mode: Mode) -> (Self, PreparedRemote) {
        let interval = match mode {
            Mode::Tunnel => Some(QuicKeepAlive::LEGACY),
            Mode::DefaultTunnel => Some(QuicKeepAlive::default()),
            _ => None,
        };
        // In memory where the host allows it: the owner unlinks the socket within the signal grace,
        // and a busy disk can hold up an unlink for hundreds of milliseconds.
        let dir = tempfile::tempdir_in(yinz_test_support::synced_fixture_parent()).unwrap();
        let root = dir.path().canonicalize().unwrap();
        write_warm_script(
            &root.join("ssh"),
            &format!(
                "{}exec '{}' --exact {test} --nocapture\n",
                if interval.is_some() {
                    "exec 3>&1 >/dev/null\n"
                } else {
                    ""
                },
                std::env::current_exe().unwrap().display()
            ),
        );
        let socket = root.join("forward.sock");
        let peer_path = root.join("peer.sock");
        let peer = UnixListener::bind(&peer_path).unwrap();
        let control_path = root.join("control.sock");
        let listener = UnixListener::bind(&control_path).unwrap();
        let control = Watched::new(Control::default());
        {
            let control = control.clone();
            std::thread::spawn(move || {
                let (stream, _) = listener.accept().unwrap();
                control.lock().writer = Some(stream.try_clone().unwrap());
                for line in BufReader::new(stream).lines() {
                    let Ok(line) = line else { break };
                    control.lock().lines.push(line);
                }
            });
        }
        let env = yinz_types::envs::EnvironmentVariables::from_data(
            [
                ("PATH".into(), root.to_str().unwrap().into()),
                (ROLE.into(), mode.as_str().into()),
                (SOCKET.into(), socket.to_str().unwrap().into()),
                (CONTROL.into(), control_path.to_str().unwrap().into()),
                (PEER.into(), peer_path.to_str().unwrap().into()),
            ]
            .into(),
        );
        let deadline = Instant::now() + default_timeout();
        let prepared = if let Some(interval) = interval {
            let mut helper = std::process::Command::new(root.join("ssh"));
            helper.envs(env.inner());
            PreparedRemote::tunnel_for_test(
                &socket,
                "host",
                "work".into(),
                helper,
                interval,
                deadline,
            )
        } else {
            PreparedRemote::forward_for_test(&socket, "host", "work".into(), &env, deadline)
        }
        .unwrap();
        assert_eq!(prepared.socket(), socket);
        let pid = std::fs::read_to_string(socket.with_extension("pid"))
            .unwrap()
            .parse()
            .unwrap();
        (
            Self {
                _dir: dir,
                socket,
                control,
                pid,
                peer,
            },
            prepared,
        )
    }

    /// The server end of a relayed attachment, once a client connected.
    pub(crate) fn accept_peer(&self) -> UnixStream {
        self.wait_for("relaying");
        // The relay connected before reporting, so the connection is already queued.
        self.peer.set_nonblocking(true).unwrap();
        let (stream, _) = self.peer.accept().unwrap();
        stream.set_nonblocking(false).unwrap();
        stream
    }

    pub(crate) fn wait_for(&self, line: &str) {
        self.control.wait_until(
            &format!("the stub forward to report {line:?}"),
            default_timeout(),
            |control| control.lines.iter().any(|seen| seen == line).then_some(()),
        );
    }

    pub(crate) fn finish_stall(&self) -> impl FnOnce() + Send + use<> {
        let control = self.control.clone();
        move || {
            writeln!(control.lock().writer.as_mut().unwrap(), "finish").unwrap();
            control.wait_until("tunnel finishing", default_timeout(), |control| {
                control
                    .lines
                    .iter()
                    .any(|line| line == "finishing")
                    .then_some(())
            });
        }
    }

    pub(crate) fn at_exec(&self) -> impl FnOnce() + use<> {
        let socket = self.socket.clone();
        let pid = self.pid;
        move || {
            assert!(!socket.exists());
            assert_eq!(
                nix::sys::wait::waitpid(
                    nix::unistd::Pid::from_raw(pid),
                    Some(nix::sys::wait::WaitPidFlag::WNOHANG)
                ),
                Err(nix::errno::Errno::ECHILD)
            );
        }
    }

    pub(crate) fn stall(&self) -> impl FnOnce() + Send + use<> {
        self.tell("stall");
        self.wait_for("stalled");
        let control = self.control.clone();
        move || {
            control.wait_until("tunnel stdin EOF", default_timeout(), |control| {
                control.lines.iter().any(|line| line == "eof").then_some(())
            })
        }
    }

    pub(crate) fn tell(&self, line: &str) {
        let mut control = self.control.lock();
        writeln!(control.writer.as_mut().unwrap(), "{line}").unwrap();
    }

    pub(crate) fn alive(&self) -> bool {
        let mut status = 0;
        unsafe { libc::waitpid(self.pid, &mut status, libc::WNOHANG) == 0 }
    }

    /// Killed and waited for by its owner, so no longer this process's child.
    pub(crate) fn reaped(&self) -> bool {
        let mut status = 0;
        let result = unsafe { libc::waitpid(self.pid, &mut status, libc::WNOHANG) };
        result == -1 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ECHILD)
    }

    pub(crate) fn socket(&self) -> &Path {
        &self.socket
    }
}

fn headless() -> (yinz_cli::args::TerminalArgs, yinz_cli::args::CliArgs) {
    (
        yinz_cli::args::TerminalArgs {
            headless: true,
            ..Default::default()
        },
        yinz_cli::args::CliArgs {
            config: Some("/missing/local-config".into()),
            ..Default::default()
        },
    )
}

#[test]
fn run_prepared_holds_the_forward_until_the_consumer_fails() {
    if stub_ssh() {
        return;
    }
    let (fixture, prepared) = Fixture::start(
        "prepared_tests::run_prepared_holds_the_forward_until_the_consumer_fails",
        Mode::Serve,
    );
    let finished = Watched::new(None);
    let consumer = {
        let finished = finished.clone();
        std::thread::spawn(move || {
            let (args, opts) = headless();
            let result = crate::run_prepared(
                crate::testing::paths(),
                args,
                opts,
                prepared,
                &Default::default(),
            );
            *finished.lock() = Some(result.map_err(|error| format!("{error:#}")));
        })
    };
    fixture.wait_for("attached");
    assert!(finished.lock().is_none(), "the consumer ended early");
    assert!(fixture.alive(), "the forward died during the attachment");
    assert!(fixture.socket().exists());
    fixture.tell("close");
    finished.wait_until(
        "the consumer to see its stream close",
        default_timeout(),
        |result| result.as_ref().map(|_| ()),
    );
    consumer.join().unwrap();
    let error = finished.lock().take().unwrap().unwrap_err();
    assert!(
        error.contains("closed the IPC stream before Exit"),
        "{error}"
    );
    assert!(fixture.reaped(), "the forward outlived its attachment");
    assert!(!fixture.socket().exists());
}

#[test]
fn run_prepared_releases_the_forward_when_attach_fails() {
    if stub_ssh() {
        return;
    }
    let (fixture, prepared) = Fixture::start(
        "prepared_tests::run_prepared_releases_the_forward_when_attach_fails",
        Mode::Unlink,
    );
    // The connect below must find no socket, not race the stub's unlink.
    fixture.wait_for("unlinked");
    assert!(!fixture.socket().exists());
    assert!(fixture.alive());
    let (args, opts) = headless();
    let error = crate::run_prepared(
        crate::testing::paths(),
        args,
        opts,
        prepared,
        &Default::default(),
    )
    .unwrap_err();
    assert!(
        format!("{error:#}")
            .contains("connect to remote session \"work\" on host through its forward"),
        "{error:#}"
    );
    assert!(fixture.reaped(), "the forward outlived the failed attach");
}

/// Nextest kills a test that takes too long, and the forward is in a process group of its own.
#[test]
fn stub_forward_ends_with_a_test_that_is_killed() {
    const OWNER: &str = "YINZ_TEST_PREPARED_KILLED_OWNER";
    const NAME: &str = "prepared_tests::stub_forward_ends_with_a_test_that_is_killed";
    if stub_ssh() {
        return;
    }
    if let Some(report) = std::env::var_os(OWNER) {
        let report = PathBuf::from(report);
        let mode = if report.ends_with("tunnel") {
            Mode::Tunnel
        } else {
            Mode::Unlink
        };
        let (fixture, _prepared) = Fixture::start(NAME, mode);
        let written = report.with_extension("new");
        std::fs::write(&written, fixture.pid.to_string()).unwrap();
        std::fs::rename(written, report).unwrap();
        loop {
            std::thread::park();
        }
    }
    let directory = tempfile::tempdir().unwrap();
    for name in ["forward", "tunnel"] {
        let report = directory.path().join(name);
        let mut owner = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", NAME, "--nocapture"])
            .env(OWNER, &report)
            .spawn()
            .unwrap();
        let observed = |what: &str, probe: &mut dyn FnMut() -> bool| {
            let deadline = Instant::now() + default_timeout();
            while !probe() {
                assert!(Instant::now() < deadline, "timed out waiting for {what}");
                std::thread::park_timeout(Duration::from_millis(10));
            }
        };
        observed("the stub to start", &mut || {
            assert!(owner.try_wait().unwrap().is_none(), "the owner ended");
            report.exists()
        });
        let stub: i32 = std::fs::read_to_string(&report).unwrap().parse().unwrap();
        let stub = nix::unistd::Pid::from_raw(stub);
        nix::sys::signal::kill(stub, None).unwrap();
        owner.kill().unwrap();
        owner.wait().unwrap();
        observed("the stub to exit", &mut || {
            nix::sys::signal::kill(stub, None) == Err(nix::errno::Errno::ESRCH)
        });
    }
}
