//! `yinz remote-relay` with the real binary, a real session and a real QUIC client.
use super::missed_server::{missed_server, with_every_server_responding};
use super::stub_ssh_host::processes;
use super::*;
use nix::sys::signal::{kill, killpg, Signal};
use nix::unistd::{getsid, Pid};
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{SocketAddr, UdpSocket},
    os::unix::{net::UnixStream, process::CommandExt},
    time::Instant,
};
use yinz_client::remote_sessions::RelayEndpoint;
use yinz_runtime::consts::{CLIENT_SERVER_CONTRACT_VERSION, REMOTE_BOOTSTRAP_VERSION, VERSION};
use yinz_test_support::{default_timeout, Watched};
use yinz_tunnel::{bridge, client, Identity, SERVER_NAME};

const WILDCARD: &str = "0.0.0.0:0";

impl Session {
    fn remote_relay(&self, fingerprint: &str, name: &str) -> Command {
        let versions = [CLIENT_SERVER_CONTRACT_VERSION, REMOTE_BOOTSTRAP_VERSION];
        self.remote_relay_for(versions, fingerprint, name)
    }

    fn remote_relay_for(
        &self,
        [contract, bootstrap]: [usize; 2],
        fingerprint: &str,
        name: &str,
    ) -> Command {
        let mut command = self.command();
        command
            .env("SSH_CONNECTION", "127.0.0.1 50000 127.0.0.1 22")
            .arg("remote-relay")
            .args(["--client-version", VERSION])
            .args(["--contract-version", &contract.to_string()])
            .args(["--bootstrap-version", &bootstrap.to_string()])
            .args(["--client-fingerprint", fingerprint])
            .args(["--", name]);
        command
    }
}

/// The processes with this client's fingerprint in their arguments. No other test has it.
pub(super) fn relays(fingerprint: &str) -> Vec<Pid> {
    processes(|arg| arg == fingerprint)
}

/// Runs a relay command for a running session as a client that keeps the relay, until the command
/// ends. A command that the session did not answer in time leaves no relay, and is run again.
fn kept(command: impl Fn() -> Command) -> std::process::Output {
    with_every_server_responding(Instant::now() + default_timeout(), || {
        let mut launcher = command().stdin(Stdio::piped()).spawn().unwrap();
        launcher.stdin.take().unwrap().write_all(b"keep\n").unwrap();
        answered(launcher.wait_with_output().unwrap())
    })
}

#[test]
fn relay_launcher_retries_a_missed_probe_but_returns_the_next_refusal() {
    let dir = tempfile::tempdir().unwrap();
    let stub = dir.path().join("launcher");
    yinz_test_support::write_warm_script(
        &stub,
        r#"
        read -r action && [ "$action" = keep ] || exit 2
        echo "$1" >&2
        exit 1
    "#,
    );
    let attempts = std::cell::Cell::new(0);
    let output = kept(|| {
        let refusal = match attempts.get() {
            0 => "Session is unresponsive; refusing to replace it",
            1 => "incompatible client",
            _ => panic!("retried a permanent refusal"),
        };
        attempts.set(attempts.get() + 1);
        let mut command = Command::new(&stub);
        command.arg(refusal).stderr(Stdio::piped());
        command
    });
    assert_eq!(attempts.get(), 2);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(output.stderr, b"incompatible client\n");
}

/// The output of a relay command, or its refusal if the session did not answer it in time.
fn answered(output: std::process::Output) -> Result<std::process::Output, String> {
    let stderr = String::from_utf8_lossy(&output.stderr);
    if !output.status.success() && missed_server(&stderr) {
        return Err(stderr.into_owned());
    }
    Ok(output)
}

pub(super) fn wait_for(what: &str, condition: impl Fn() -> bool + Sync) {
    let met = Watched::new(false);
    std::thread::scope(|scope| {
        let (met, condition) = (&met, &condition);
        scope.spawn(move || {
            let deadline = std::time::Instant::now() + default_timeout();
            while std::time::Instant::now() < deadline {
                if condition() {
                    *met.lock() = true;
                    return;
                }
            }
        });
        met.wait_until(what, default_timeout(), |met| met.then_some(()));
    });
}

/// The inodes of this host's IPv4 UDP sockets, each with its local address in the kernel's notation.
#[cfg(target_os = "linux")]
fn udp_sockets() -> Vec<(String, String)> {
    let table = fs::read_to_string("/proc/net/udp").unwrap();
    let sockets = table.lines().skip(1).map(|line| {
        let fields: Vec<_> = line.split_ascii_whitespace().collect();
        (fields[1].to_owned(), fields[9].to_owned())
    });
    sockets.collect()
}

/// Asks the session for its connection status over `stream`.
pub(super) fn assert_session_answers(stream: UnixStream) {
    use interprocess::local_socket::traits::Stream;
    let stream: interprocess::local_socket::Stream =
        interprocess::os::unix::uds_local_socket::Stream::from(stream).into();
    stream.set_recv_timeout(Some(default_timeout())).unwrap();
    let mut sender = IpcSenderWithContext::<ClientToServerMsg>::new(stream);
    let mut receiver = sender.get_receiver::<ServerToClientMsg>().unwrap();
    sender
        .send_client_msg(ClientToServerMsg::ConnStatus)
        .unwrap();
    assert!(matches!(
        receiver.recv_server_msg(),
        IpcRecv::Msg(ServerToClientMsg::Connected { .. }, _)
    ));
}

#[test]
fn the_relay_outlives_its_launcher_and_leaves_nothing_behind() {
    let session = Session::new();
    session.success(&["attach", "--create-background", NAME]);
    session.wait_for_panes(false);
    let identity = Identity::generate().unwrap();
    let fingerprint = identity.fingerprint().to_string();

    // Keeps the launcher's process group in existence, as the shell of an SSH connection would.
    let mut group = Command::new("sleep")
        .arg("1000")
        .process_group(0)
        .spawn()
        .unwrap();
    let group_id = Pid::from_raw(group.id() as i32);
    // Returns only when nothing holds the pipes, which is also what sshd waits for.
    let output = kept(|| {
        let mut command = session.remote_relay(&fingerprint, NAME);
        command.process_group(group_id.as_raw());
        command
    });
    assert!(output.status.success(), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    let line = String::from_utf8(output.stdout).unwrap();
    let endpoint: RelayEndpoint = serde_json::from_str(&line).unwrap();
    assert_eq!(
        line,
        format!(
            "{{\"port\":{},\"fingerprint\":\"{}\"}}\n",
            endpoint.port, endpoint.fingerprint
        )
    );
    assert!((60000..=61000).contains(&endpoint.port), "{line}");

    let running = relays(&fingerprint);
    let [relay] = running[..] else {
        panic!("expected one relay, found {running:?}");
    };
    // It leads a process session of its own.
    assert_eq!(getsid(Some(relay)).unwrap(), relay);
    killpg(group_id, Signal::SIGKILL).unwrap();
    group.wait().unwrap();

    let address = SocketAddr::from(([127, 0, 0, 1], endpoint.port));
    assert!(UdpSocket::bind(address).is_err());
    // Only on the address from SSH_CONNECTION: a wildcard socket would hold the port on every
    // loopback address. macOS has only 127.0.0.1, and no /proc.
    #[cfg(target_os = "linux")]
    let socket = {
        UdpSocket::bind(("127.0.0.2", endpoint.port)).unwrap();
        // The kernel prints the address as a number in its own byte order.
        let local = format!(
            "{:08X}:{:04X}",
            u32::from_ne_bytes([127, 0, 0, 1]),
            endpoint.port
        );
        let sockets = udp_sockets();
        let own = sockets.iter().find(|(address, _)| *address == local);
        own.expect("the relay's socket is not listed").1.clone()
    };
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let (tunnel, connection) = runtime.block_on(async {
        let relay = endpoint.fingerprint.parse().unwrap();
        let tunnel = client(WILDCARD.parse().unwrap(), identity, relay).unwrap();
        let connecting = tunnel.connect(address, SERVER_NAME).unwrap();
        let connection = tokio::time::timeout(default_timeout(), connecting)
            .await
            .expect("the relay did not answer")
            .unwrap();
        (tunnel, connection)
    });
    let open = || {
        let (local, remote) = UnixStream::pair().unwrap();
        runtime.block_on(async {
            let (send, recv) = connection.open_bi().await.unwrap();
            remote.set_nonblocking(true).unwrap();
            let remote = tokio::net::UnixStream::from_std(remote).unwrap();
            tokio::spawn(bridge(remote, send, recv));
        });
        local
    };
    // Both are open before either is used.
    let streams = [open(), open()];
    streams.into_iter().for_each(assert_session_answers);

    runtime.block_on(async {
        connection.close(0u32.into(), b"");
        tokio::time::timeout(default_timeout(), tunnel.wait_idle())
            .await
            .expect("the tunnel did not close");
    });
    wait_for("the relay to exit", || relays(&fingerprint).is_empty());
    // The relay's own socket, because another relay on this host may take the port at once. A process
    // loses its arguments shortly before its sockets, hence the wait.
    #[cfg(target_os = "linux")]
    wait_for("the relay's socket to close", || {
        udp_sockets().iter().all(|(_, inode)| *inode != socket)
    });
    assert!(session.list_panes().is_some(), "the session is gone");
}

/// The relay ends itself after 30 s without a client, so this must be over well before that.
#[test]
fn a_client_that_goes_away_without_keeping_the_relay_ends_it() {
    let session = Session::new();
    session.success(&["attach", "--create-background", NAME]);
    session.wait_for_panes(false);
    let deadline = Instant::now() + default_timeout();
    let ended = |fingerprint: &str, launcher: std::process::Child, started: Instant| {
        let output = answered(launcher.wait_with_output().unwrap())?;
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert_eq!(relays(fingerprint), []);
        let took = started.elapsed();
        assert!(took < Duration::from_secs(20), "{took:?}");
        Ok(())
    };

    // Its input ends after it has read the endpoint.
    with_every_server_responding(deadline, || {
        let (fingerprint, started) = (new_fingerprint(), Instant::now());
        let mut launcher = session
            .remote_relay(&fingerprint, NAME)
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        BufReader::new(launcher.stdout.as_mut().unwrap())
            .read_line(&mut line)
            .unwrap();
        let running = relays(&fingerprint).len();
        drop(launcher.stdin.take());
        ended(&fingerprint, launcher, started)?;
        serde_json::from_str::<RelayEndpoint>(&line).unwrap();
        assert_eq!(running, 2, "the launcher and the relay");
        Ok(())
    });

    // Its input stays open, but nobody can read the endpoint.
    with_every_server_responding(deadline, || {
        let (reader, writer) = std::io::pipe().unwrap();
        drop(reader);
        let (fingerprint, started) = (new_fingerprint(), Instant::now());
        let mut launcher = session
            .remote_relay(&fingerprint, NAME)
            .stdin(Stdio::piped())
            .stdout(writer)
            .spawn()
            .unwrap();
        // Taken, because waiting would close it.
        let _input = launcher.stdin.take();
        ended(&fingerprint, launcher, started)
    });
    assert!(session.list_panes().is_some(), "the session is gone");
}

/// Both ends of the tunnel as their own processes, started as a client starts them.
struct Tunnel {
    fingerprint: String,
    socket: PathBuf,
    helper: std::process::Child,
    /// The helper's reports after `ready`.
    status: BufReader<std::process::ChildStdout>,
    /// The helper ends with it, so a test that fails leaves neither process behind.
    stdin: std::process::ChildStdin,
}

impl Tunnel {
    fn start(session: &Session) -> Self {
        let identity = Identity::generate().unwrap();
        let fingerprint = identity.fingerprint().to_string();
        let output = kept(|| session.remote_relay(&fingerprint, NAME));
        assert!(output.status.success(), "{output:?}");
        let endpoint: RelayEndpoint = serde_json::from_slice(&output.stdout).unwrap();

        let socket = session.0.path().join("tunnel/t.sock");
        let mut helper = session
            .command()
            .args(["remote-tunnel", "--relay"])
            .arg(format!("127.0.0.1:{}", endpoint.port))
            .args(["--relay-fingerprint", &endpoint.fingerprint, "--socket"])
            .arg(&socket)
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = helper.stdin.take().unwrap();
        writeln!(stdin, "{}", identity.to_secret_line()).unwrap();
        let mut status = String::new();
        let mut stdout = BufReader::new(helper.stdout.take().unwrap());
        // Ends at the latest when the helper gives up on the relay.
        stdout.read_line(&mut status).unwrap();
        if status != "ready\n" {
            drop(stdin);
            panic!("{status:?}: {:?}", helper.wait_with_output().unwrap());
        }
        Self {
            fingerprint,
            socket,
            helper,
            status: stdout,
            stdin,
        }
    }

    fn signal_relay(&self, signal: Signal) {
        let running = relays(&self.fingerprint);
        let [relay] = running[..] else {
            panic!("expected one relay, found {running:?}");
        };
        kill(relay, signal).unwrap();
    }

    /// Ends the helper's stdin. The relay must then exit far sooner than its idle timeout, which
    /// shows that the helper told it that the connection is over.
    fn stop(self) {
        drop(self.stdin);
        let output = self.helper.wait_with_output().unwrap();
        assert!(output.status.success(), "{output:?}");
        assert!(output.stderr.is_empty(), "{output:?}");
        assert!(!self.socket.exists());
        wait_for("the relay to exit", || relays(&self.fingerprint).is_empty());
    }
}

#[test]
fn the_real_helper_reaches_the_session_through_the_real_relay() {
    let session = Session::new();
    session.success(&["attach", "--create-background", NAME]);
    session.wait_for_panes(false);
    let tunnel = Tunnel::start(&session);

    // Both are open before either is used.
    let streams = [(); 2].map(|()| UnixStream::connect(&tunnel.socket).unwrap());
    streams.into_iter().for_each(assert_session_answers);

    tunnel.stop();
    assert!(session.list_panes().is_some(), "the session is gone");
}

#[test]
fn a_relay_that_is_stopped_ends_the_helper_and_not_the_session() {
    let session = Session::new();
    session.success(&["attach", "--create-background", NAME]);
    session.wait_for_panes(false);
    let server = server_pid(&session);
    for signal in [Signal::SIGTERM, Signal::SIGINT, Signal::SIGHUP] {
        let tunnel = Tunnel::start(&session);
        assert_session_answers(UnixStream::connect(&tunnel.socket).unwrap());
        let stopped = Instant::now();
        tunnel.signal_relay(signal);
        // Its stdin stays open, so nothing else ends it.
        let output = tunnel.helper.wait_with_output().unwrap();
        let took = stopped.elapsed();
        drop(tunnel.stdin);
        assert_eq!(output.status.code(), Some(1), "{signal}: {output:?}");
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(
            stderr.contains("the relay was stopped"),
            "{signal}: {stderr}"
        );
        assert!(took < Duration::from_secs(20), "{signal}: {took:?}");
        assert!(!tunnel.socket.exists());
        wait_for("the relay to exit", || {
            relays(&tunnel.fingerprint).is_empty()
        });
        assert!(session.list_panes().is_some(), "the session is gone");
        assert_eq!(server_pid(&session), server, "the server was replaced");
    }
}

/// Nothing can tell the helper, so it only reports the silence. docs/REMOTE_SESSIONS.md describes
/// what that means for a window.
#[test]
fn a_relay_that_is_killed_leaves_the_helper_waiting_and_the_session_reachable() {
    let session = Session::new();
    session.success(&["attach", "--create-background", NAME]);
    session.wait_for_panes(false);
    let server = server_pid(&session);
    let mut tunnel = Tunnel::start(&session);
    let mut idle = UnixStream::connect(&tunnel.socket).unwrap();
    tunnel.signal_relay(Signal::SIGKILL);

    let mut status = String::new();
    // Ends at the latest when the helper gives up on the relay.
    tunnel.status.read_line(&mut status).unwrap();
    assert_eq!(status, "contact-lost\n");
    assert!(tunnel.helper.try_wait().unwrap().is_none());
    idle.set_nonblocking(true).unwrap();
    let read = idle.read(&mut [0]).map_err(|error| error.kind());
    assert_eq!(read, Err(std::io::ErrorKind::WouldBlock));
    tunnel.stop();

    let tunnel = Tunnel::start(&session);
    assert_session_answers(UnixStream::connect(&tunnel.socket).unwrap());
    assert_eq!(server_pid(&session), server, "the server was replaced");
    tunnel.stop();
}

/// The helper is stopped while it still has far more input than the congestion window lets out.
#[test]
fn a_helper_that_is_stopped_with_queued_input_ends_the_relay() {
    let session = Session::new();
    session.success(&["attach", "--create-background", NAME]);
    session.wait_for_panes(false);
    let tunnel = Tunnel::start(&session);

    // A frame that announces more than is sent, so the session goes on reading and never replies.
    let mut input = vec![0; 900_000];
    input[..4].copy_from_slice(&4_000_000u32.to_le_bytes());
    let mut stream = UnixStream::connect(&tunnel.socket).unwrap();
    stream.write_all(&input).unwrap();
    drop(stream);

    tunnel.stop();
    assert!(session.list_panes().is_some(), "the session is gone");
}

/// A stalled reader is ordinary for a tunnel, whose client can lose its path for minutes. Each reply
/// goes into the client's send queue, and the one that does not fit ends this connection only.
#[test]
fn a_client_that_never_reads_its_replies_does_not_end_the_session() {
    use interprocess::local_socket::traits::Stream;
    /// Several times the 5000 messages that the session queues for a client. It sends two for each
    /// request.
    const REQUESTS: usize = 20_000;
    /// A write that waits this long has met a session that no longer reads this connection.
    const BLOCKED: Duration = Duration::from_secs(10);

    let session = Session::new();
    session.success(&["attach", "--create-background", NAME]);
    session.wait_for_panes(false);
    let server = server_pid(&session);

    let stream = UnixStream::connect(session.socket()).unwrap();
    let stream: interprocess::local_socket::Stream =
        interprocess::os::unix::uds_local_socket::Stream::from(stream).into();
    stream.set_send_timeout(Some(BLOCKED)).unwrap();
    let mut sender = IpcSenderWithContext::<ClientToServerMsg>::new(stream);
    let mut receiver = sender.get_receiver::<ServerToClientMsg>().unwrap();
    let sent = (0..REQUESTS)
        .take_while(|id| {
            sender
                .send_client_msg(ClientToServerMsg::DataRequest {
                    request_id: id.to_string(),
                    request: yinz_types::cli::DataRequest::Catalog {
                        namespace: Some("no-such-namespace".into()),
                    },
                })
                .is_ok()
        })
        .count();
    println!("{sent} requests were sent");

    // The replies that were queued before the overflow, then the end of the connection.
    let deadline = std::time::Instant::now() + default_timeout();
    let mut replies = 0;
    loop {
        match receiver.recv_server_msg_until(deadline) {
            IpcRecv::Msg(ServerToClientMsg::DataResponse { .. }, _) => replies += 1,
            IpcRecv::Msg(..) => {},
            IpcRecv::Eof => break,
            _ => panic!("the connection is still open after {replies} replies"),
        }
    }
    assert!(
        (1..sent).contains(&replies),
        "{replies} replies to {sent} requests: the queue never overflowed"
    );
    assert!(session.list_panes().is_some(), "the session is gone");
    assert_eq!(server_pid(&session), server, "the server was replaced");
}

/// Runs a relay command that must fail, and returns its stderr.
fn refused(mut command: Command, fingerprint: &str) -> String {
    let output = command.output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(output.stdout.is_empty(), "{output:?}");
    assert_eq!(relays(fingerprint), []);
    stderr
}

fn new_fingerprint() -> String {
    Identity::generate().unwrap().fingerprint().to_string()
}

#[test]
fn a_missing_session_is_reported_as_missing() {
    let session = Session::new();
    let fingerprint = new_fingerprint();
    let directory = session.socket().parent().unwrap().to_owned();
    for exists in [true, false] {
        if !exists {
            // As after a reboot, which clears the runtime directory.
            fs::remove_dir_all(&directory).unwrap();
        }
        let stderr = refused(session.remote_relay(&fingerprint, NAME), &fingerprint);
        assert!(
            stderr.contains("YINZ_REMOTE_ERROR \"session_missing\"")
                && stderr.contains("does not exist"),
            "directory exists: {exists}: {stderr}"
        );
    }
}

#[test]
fn an_unresponsive_session_gets_no_relay() {
    let session = Session::new();
    let fingerprint = new_fingerprint();
    let _listener = std::os::unix::net::UnixListener::bind(session.socket()).unwrap();
    let stderr = refused(session.remote_relay(&fingerprint, NAME), &fingerprint);
    assert!(
        stderr.contains("YINZ_REMOTE_ERROR \"unresponsive\""),
        "{stderr}"
    );
    fs::remove_file(session.socket()).unwrap();
}

#[test]
fn the_client_can_name_neither_a_path_nor_a_bad_fingerprint() {
    let session = Session::new();
    let fingerprint = new_fingerprint();
    let socket = session.socket();
    for name in [socket.to_str().unwrap(), "../cv1/recreation", "..", ""] {
        let stderr = refused(session.remote_relay(&fingerprint, name), &fingerprint);
        assert!(
            stderr.to_lowercase().contains("session name"),
            "{name:?}: {stderr}"
        );
    }
    let short = &fingerprint[1..];
    let stderr = refused(session.remote_relay(short, NAME), short);
    assert!(stderr.contains("--client-fingerprint"), "{stderr}");
}

#[test]
fn a_version_mismatch_is_reported_before_anything_is_created() {
    let session = Session::new();
    let directory = session.socket().parent().unwrap().to_owned();
    fs::remove_dir_all(&directory).unwrap();
    for versions in [
        [999_999, REMOTE_BOOTSTRAP_VERSION],
        [CLIENT_SERVER_CONTRACT_VERSION, 999_999],
    ] {
        // Everything else is wrong too, and must not be what is reported.
        let fingerprint = format!("not a fingerprint {}", new_fingerprint());
        let command = session.remote_relay_for(versions, &fingerprint, "../elsewhere");
        let stderr = refused(command, &fingerprint);
        assert!(
            stderr.contains("YINZ_REMOTE_ERROR \"compatibility\"") && stderr.contains("999999"),
            "{versions:?}: {stderr}"
        );
    }
    assert!(!directory.exists(), "the socket directory was created");
    for name in ["home", "config", "data", "cache", "tmp", "runtime"] {
        let created: Vec<_> = fs::read_dir(session.0.path().join(name))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        assert!(created.is_empty(), "{created:?}");
    }
}
