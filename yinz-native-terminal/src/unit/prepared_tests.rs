//! `run_prepared` owns its forward for exactly the attachment's lifetime. The forward is served
//! by this test binary, re-executed as the `ssh` on the prepared environment's `PATH`.
use std::{
    io::{BufRead, BufReader, Write},
    os::unix::net::{UnixListener, UnixStream},
    path::{Path, PathBuf},
    time::Instant,
};
use yinz_client::remote_sessions::PreparedRemote;
use yinz_ipc::ipc::{ClientToServerMsg, IpcReceiverWithContext, IpcRecv};
use yinz_test_support::{default_timeout, write_warm_script, Watched};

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
}

impl Mode {
    fn as_str(self) -> &'static str {
        match self {
            Mode::Serve => "serve",
            Mode::Unlink => "unlink",
            Mode::Relay => "relay",
        }
    }
}

/// Serve the forward when this process is the stub `ssh`; true when it was.
pub(crate) fn stub_ssh() -> bool {
    let Ok(role) = std::env::var(ROLE) else {
        return false;
    };
    let socket = PathBuf::from(std::env::var_os(SOCKET).unwrap());
    std::fs::write(socket.with_extension("pid"), std::process::id().to_string()).unwrap();
    let listener = UnixListener::bind(&socket).unwrap();
    // `HostForward::start_until`'s readiness check.
    drop(listener.accept().unwrap());
    let mut control = UnixStream::connect(std::env::var_os(CONTROL).unwrap()).unwrap();
    if role == Mode::Unlink.as_str() {
        std::fs::remove_file(&socket).unwrap();
        drop(listener);
        writeln!(control, "unlinked").unwrap();
    } else if role == Mode::Relay.as_str() {
        let (stream, _) = listener.accept().unwrap();
        let peer = UnixStream::connect(std::env::var_os(PEER).unwrap()).unwrap();
        writeln!(control, "relaying").unwrap();
        let pipe = |mut from: UnixStream, mut to: UnixStream| {
            move || {
                let _ = std::io::copy(&mut from, &mut to);
                let _ = to.shutdown(std::net::Shutdown::Write);
            }
        };
        std::thread::spawn(pipe(stream.try_clone().unwrap(), peer.try_clone().unwrap()));
        std::thread::spawn(pipe(peer, stream));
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
        let mut line = String::new();
        BufReader::new(&control).read_line(&mut line).unwrap();
        assert_eq!(line.trim(), "close");
        drop(receiver);
    }
    // Held until the owner kills it.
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
    /// Where a [`Mode::Relay`] forward delivers its attachment.
    peer: UnixListener,
}

impl Fixture {
    pub(crate) fn start(test: &str, mode: Mode) -> (Self, PreparedRemote) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        write_warm_script(
            &root.join("ssh"),
            &format!(
                "exec '{}' --exact {test} --nocapture\n",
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
        let prepared = PreparedRemote::forward_for_test(
            &socket,
            "host",
            "work".into(),
            &env,
            Instant::now() + default_timeout(),
        )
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

    /// The server end of a [`Mode::Relay`] forward's attachment, once a client connected.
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
