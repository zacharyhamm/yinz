//! The QUIC tunnel over the fixture's real network: `yinz remote-relay` started through ssh on the
//! far machine, `yinz remote-tunnel` here, and one stream to a real session through both.
//!
//! A native window starts the two together. This test starts them itself, to put a switch between
//! them that changes the client's address. It needs `target/debug/yinz`, which
//! `cargo x remote-test --test` builds and nextest does not.
use super::*;
use std::io::{BufRead, BufReader};
use std::net::{Shutdown, SocketAddr, UdpSocket};
use std::process::{Child, ChildStdin, ExitStatus};
use std::sync::atomic::{AtomicBool, AtomicUsize};
use yinz_ipc::ipc::{
    ClientToServerMsg, IpcReceiverWithContext, IpcRecv, IpcSenderWithContext, ServerToClientMsg,
};
use yinz_test_support::remote_link::{LinkProfile, Profile};
use yinz_test_support::Watched;
use yinz_tunnel::Identity;
use yinz_types::cli::DataRequest;

/// Requests that may be unanswered at once. The session queues two messages for each, and gives up
/// on a client with 5000, so a cut of any length stays far below that.
const WINDOW: usize = 200;
/// Makes each request and each reply several datagrams long.
const PAYLOAD: usize = 4096;
/// New bytes must arrive this soon after the path returns. They take well under a second here.
/// Quinn's own controller would need minutes.
const RESUME: Duration = Duration::from_secs(15);

// ---------------------------------------------------------------------------
// Processes on this machine
// ---------------------------------------------------------------------------

#[derive(Default)]
struct Printed {
    lines: Vec<String>,
    stderr: String,
    closed: usize,
}

/// A process with piped input and output, killed on drop.
struct Running {
    child: Child,
    stdin: Option<ChildStdin>,
    printed: Watched<Printed>,
}

impl Running {
    fn start(command: &mut Command) -> Self {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap_or_else(|e| panic!("failed to run {command:?}: {e}"));
        let printed = Watched::new(Printed::default());
        let stdout = BufReader::new(child.stdout.take().unwrap());
        let lines = printed.clone();
        std::thread::spawn(move || {
            for line in stdout.lines().map_while(Result::ok) {
                lines.lock().lines.push(line);
            }
            lines.lock().closed += 1;
        });
        let stderr = BufReader::new(child.stderr.take().unwrap());
        let errors = printed.clone();
        std::thread::spawn(move || {
            for line in stderr.lines().map_while(Result::ok) {
                let mut printed = errors.lock();
                printed.stderr.push_str(&line);
                printed.stderr.push('\n');
            }
            errors.lock().closed += 1;
        });
        Self {
            stdin: child.stdin.take(),
            child,
            printed,
        }
    }

    fn write_line(&mut self, line: &str) {
        writeln!(self.stdin.as_mut().unwrap(), "{line}").expect("the process closed its stdin");
    }

    fn line_count(&self) -> usize {
        self.printed.lock().lines.len()
    }

    /// Wait for `line` among those printed after the first `seen`.
    fn wait_for_line(&self, line: &str, seen: usize, limit: Duration) {
        let found = self.printed.wait_until_described(
            &format!("the line {line:?}"),
            limit,
            |printed| {
                let found = printed.lines[seen..].iter().any(|printed| printed == line);
                (found || printed.closed == 2).then_some(found)
            },
            describe,
        );
        assert!(
            found,
            "it ended before {line:?}: {}",
            describe(&self.printed.lock())
        );
    }

    /// Wait for the process to end by itself.
    fn wait_for_exit(&mut self, limit: Duration) -> (ExitStatus, String) {
        let stderr = self.printed.wait_until_described(
            "the process to exit",
            limit,
            |printed| (printed.closed == 2).then(|| printed.stderr.clone()),
            describe,
        );
        (self.child.wait().unwrap(), stderr)
    }
}

fn describe(printed: &Printed) -> String {
    format!("stdout {:?}, stderr {:?}", printed.lines, printed.stderr)
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

// ---------------------------------------------------------------------------
// The client's address
// ---------------------------------------------------------------------------

/// A UDP port on this machine that leads to the relay through one of two forwarder containers, each
/// with its own address on the far network. Changing the forwarder is a change of the client's
/// address, and as after a real one, nothing arrives at the old address any more.
struct Switch {
    address: SocketAddr,
    current: Arc<AtomicUsize>,
    /// Datagrams from the relay that came back through each forwarder while it was the current one.
    returned: Arc<[AtomicUsize; 2]>,
    stop: Arc<AtomicBool>,
}

impl Switch {
    fn start(forwarders: [SocketAddr; 2]) -> Self {
        let bind = || {
            let socket = UdpSocket::bind("127.0.0.1:0").expect("failed to bind a UDP socket");
            // So that the threads notice `stop`.
            socket
                .set_read_timeout(Some(Duration::from_millis(100)))
                .unwrap();
            socket
        };
        let front = Arc::new(bind());
        let backs = forwarders.map(|forwarder| {
            let back = bind();
            back.connect(forwarder).unwrap();
            Arc::new(back)
        });
        let switch = Self {
            address: front.local_addr().unwrap(),
            current: Arc::default(),
            returned: Arc::default(),
            stop: Arc::default(),
        };
        let helper = Arc::new(OnceLock::new());
        for (index, back) in backs.iter().enumerate() {
            let (front, back, helper) = (front.clone(), back.clone(), helper.clone());
            let (current, returned) = (switch.current.clone(), switch.returned.clone());
            let stop = switch.stop.clone();
            std::thread::spawn(move || {
                let mut datagram = [0; 65536];
                while !stop.load(Ordering::Relaxed) {
                    // An error is a timeout, or an earlier datagram that was refused.
                    let Ok(size) = back.recv(&mut datagram) else {
                        continue;
                    };
                    if current.load(Ordering::SeqCst) == index
                        && let Some(helper) = helper.get()
                    {
                        returned[index].fetch_add(1, Ordering::SeqCst);
                        let _ = front.send_to(&datagram[..size], helper);
                    }
                }
            });
        }
        let (current, stop) = (switch.current.clone(), switch.stop.clone());
        std::thread::spawn(move || {
            let mut datagram = [0; 65536];
            while !stop.load(Ordering::Relaxed) {
                if let Ok((size, from)) = front.recv_from(&mut datagram) {
                    let _ = helper.set(from);
                    let _ = backs[current.load(Ordering::SeqCst)].send(&datagram[..size]);
                }
            }
        });
        switch
    }

    fn move_to(&self, forwarder: usize) {
        self.current.store(forwarder, Ordering::SeqCst);
    }

    fn returned(&self, forwarder: usize) -> usize {
        self.returned[forwarder].load(Ordering::SeqCst)
    }
}

impl Drop for Switch {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

// ---------------------------------------------------------------------------
// The stream
// ---------------------------------------------------------------------------

/// A sequence number and bytes that follow from it, so that a lost, repeated, moved or changed byte
/// makes a different payload.
fn payload(seq: usize) -> String {
    let mut payload = format!("{seq:010} ");
    let mut state = seq as u64;
    while payload.len() < PAYLOAD {
        // Knuth's MMIX generator. Its high bits are the good ones.
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        payload.push(char::from(b'0' + (state >> 58) as u8));
    }
    payload
}

#[derive(Default)]
struct Progress {
    sent: usize,
    answered: usize,
    /// Set to end the sender after the request it is on.
    finish: bool,
    /// How the session's side of the stream ended.
    ended: Option<Result<(), String>>,
}

/// One connection to the session that is always waiting for replies. The session returns the ID of a
/// request unchanged and answers in order, so the replies check the bytes of both directions.
struct Echo {
    progress: Watched<Progress>,
    stream: UnixStream,
}

impl Echo {
    fn start(socket: &Path) -> Self {
        let stream = UnixStream::connect(socket).expect("failed to connect to the helper");
        let ipc: interprocess::local_socket::Stream =
            interprocess::os::unix::uds_local_socket::Stream::from(stream.try_clone().unwrap())
                .into();
        let sender = IpcSenderWithContext::<ClientToServerMsg>::new(ipc);
        let receiver = sender.get_receiver::<ServerToClientMsg>().unwrap();
        let progress = Watched::new(Progress::default());
        let echo = Self {
            progress: progress.clone(),
            stream: stream.try_clone().unwrap(),
        };
        let shared = progress.clone();
        std::thread::spawn(move || send_requests(sender, &stream, &shared));
        std::thread::spawn(move || {
            let ended = check_replies(receiver, &progress);
            progress.lock().ended = Some(ended);
        });
        echo
    }

    /// Requests sent and replies received so far.
    fn counts(&self) -> (usize, usize) {
        let progress = self.progress.lock();
        (progress.sent, progress.answered)
    }

    fn wait_for_replies(&self, what: &str, total: usize, limit: Duration) {
        let early_end = self.progress.wait_until_described(
            what,
            limit,
            |progress| {
                let done = progress.answered >= total;
                (done || progress.ended.is_some()).then(|| progress.ended.clone())
            },
            |progress| format!("{} of {total} replies", progress.answered),
        );
        assert_eq!(early_end, None, "the stream ended while waiting for {what}");
    }

    /// End the client's direction, and return the number of requests once the session has ended its
    /// own.
    fn finish(&self) -> usize {
        self.progress.lock().finish = true;
        let ended = self.progress.wait_until_described(
            "the session to end the stream",
            Duration::from_secs(30),
            |progress| progress.ended.clone(),
            |progress| format!("{} replies to {}", progress.answered, progress.sent),
        );
        assert_eq!(ended, Ok(()));
        let (sent, answered) = self.counts();
        assert_eq!(answered, sent, "replies are missing");
        sent
    }
}

impl Drop for Echo {
    fn drop(&mut self) {
        // Ends both threads if the test failed.
        self.progress.lock().finish = true;
        let _ = self.stream.shutdown(Shutdown::Both);
    }
}

fn send_requests(
    mut sender: IpcSenderWithContext<ClientToServerMsg>,
    stream: &UnixStream,
    progress: &Watched<Progress>,
) {
    for seq in 0.. {
        // The longest wait is the cut, which the test limits.
        let finish = progress.wait_until("room for a request", Duration::from_secs(600), |now| {
            (now.finish || now.ended.is_some() || now.sent - now.answered < WINDOW)
                .then_some(now.finish || now.ended.is_some())
        });
        if finish {
            break;
        }
        progress.lock().sent += 1;
        let request = ClientToServerMsg::DataRequest {
            request_id: payload(seq),
            request: DataRequest::Catalog {
                namespace: Some("no-such-namespace".into()),
            },
        };
        // The receiver reports why the stream ended.
        if sender.send_client_msg(request).is_err() {
            break;
        }
    }
    let _ = stream.shutdown(Shutdown::Write);
}

fn check_replies(
    mut receiver: IpcReceiverWithContext<ServerToClientMsg>,
    progress: &Watched<Progress>,
) -> Result<(), String> {
    for seq in 0.. {
        let (request_id, result) = loop {
            match receiver.recv_server_msg() {
                IpcRecv::Msg(ServerToClientMsg::DataResponse { request_id, result }, _) => {
                    break (request_id, result)
                },
                IpcRecv::Msg(ServerToClientMsg::UnblockInputThread, _) => {},
                // The session's last message, which the end of the stream may cut off.
                IpcRecv::Msg(ServerToClientMsg::Exit { .. }, _) | IpcRecv::Eof => return Ok(()),
                IpcRecv::Msg(other, _) => return Err(format!("unexpected message {other:?}")),
                IpcRecv::Malformed => return Err(format!("a malformed frame after reply {seq}")),
                IpcRecv::Idle => {},
            }
        };
        if request_id != payload(seq) {
            return Err(format!("reply {seq} has the ID {request_id:?}"));
        }
        if result.as_deref() != Ok("[]") {
            return Err(format!("reply {seq} is {result:?}"));
        }
        progress.lock().answered += 1;
    }
    unreachable!("the loop has no end")
}

// ---------------------------------------------------------------------------
// The test
// ---------------------------------------------------------------------------

/// The reason for the tunnel: a stream outlives an outage that ends every SSH connection, on a path
/// that comes back with another client address.
#[test]
#[ignore = "requires the Docker SSH fixture"]
fn a_stream_survives_a_cut_longer_than_ssh_keepalive_and_a_new_client_address() {
    let yinz = repo_root().join("target/debug/yinz");
    assert!(
        yinz.exists(),
        "no {}. Run 'cargo x build' first, also after every change",
        yinz.display()
    );
    test_env();
    proxy_set_enabled(true);
    let session = FarSession::create(format!("quic-tunnel-{}", std::process::id()));
    let server = || remote_pids(&format!("yinz --server .*/{}( |$)", session.0));
    let first_server = server();
    assert_eq!(first_server.len(), 1, "expected one server");

    // The relay runs on although the ssh that started it has ended, on both machines.
    let identity = Identity::generate().unwrap();
    let relay = FarRelay::start(&session, &identity.fingerprint().to_string());
    let sshd = relay.sshd.to_string();
    wait_for_remote("the sshd that started the relay to exit", || {
        remote_exec(&["ps", "-o", "pid=", "-p", &sshd]).is_empty()
    });
    assert_eq!(relay.pids().len(), 1, "expected one relay");
    let port = relay.endpoint.port;
    assert!(
        (60000..=60003).contains(&port),
        "the relay took port {port}, and the fixture publishes only 60000 to 60003. Something else \
         on the far machine holds those"
    );

    let switch = Switch::start([
        SocketAddr::from(([127, 0, 0, 1], port)),
        SocketAddr::from(([127, 0, 0, 1], port - 60000 + 2230)),
    ]);
    // Short, because a socket's path is limited to about 100 bytes.
    let directory = tempfile::Builder::new()
        .prefix("yq-")
        .tempdir_in("/tmp")
        .unwrap();
    let socket = directory.path().join("t.sock");
    let mut helper = Running::start(
        Command::new(&yinz)
            .args(["remote-tunnel", "--relay", &switch.address.to_string()])
            .args(["--relay-fingerprint", &relay.endpoint.fingerprint])
            .arg("--socket")
            .arg(&socket),
    );
    helper.write_line(&identity.to_secret_line());
    helper.wait_for_line("ready", 0, SETTLE);
    let echo = Echo::start(&socket);
    echo.wait_for_replies("replies on the clean link", 2 * WINDOW, SETTLE);

    // What Yinz's SSH transport would do in this outage.
    let mut ssh = Running::start(
        Command::new("ssh")
            .args(yinz_process::ssh::ssh_forward_args(&Default::default()))
            // The fixture's configuration hides the reason for the exit.
            .args(["-o", "LogLevel=INFO", HOST, "cat"]),
    );
    ssh.write_line("connected");
    ssh.wait_for_line("connected", 0, SETTLE);

    let mut link = LinkProfile::apply(&repo_root(), Profile::Rtt150).unwrap();
    let (_, answered) = echo.counts();
    // More than were on the way before the link became slow.
    echo.wait_for_replies(
        "replies on the slow link",
        answered + WINDOW + 20,
        Duration::from_secs(60),
    );
    let statuses = helper.line_count();
    link.set(Profile::Cut).unwrap();
    let cut = Instant::now();
    helper.wait_for_line("contact-lost", statuses, SETTLE);
    // The helper has heard nothing for 3 s, so nothing is on the way any more.
    let (sent, answered) = echo.counts();
    assert!(sent > answered, "no request was outstanding in the cut");
    let through_first = switch.returned(0);

    let (status, stderr) = ssh.wait_for_exit(Duration::from_secs(120));
    println!(
        "ssh gave up {:.1} s into the cut",
        cut.elapsed().as_secs_f64()
    );
    assert_eq!(status.code(), Some(255), "{stderr}");
    assert!(stderr.contains("not responding"), "{stderr}");
    assert_eq!(echo.counts().1, answered, "replies came through the cut");
    assert_eq!(switch.returned(0), through_first, "the cut leaks");

    let statuses = helper.line_count();
    assert_eq!(switch.returned(1), 0);
    switch.move_to(1);
    link.set(Profile::Clean).unwrap();
    let restored = Instant::now();
    echo.wait_for_replies("replies after the cut", answered + 1, RESUME);
    println!(
        "new bytes arrived {:.2} s after the path returned",
        restored.elapsed().as_secs_f64()
    );
    helper.wait_for_line("contact-restored", statuses, SETTLE);

    // Requests sent after each move, and their replies: more than a window beyond those already on
    // the way.
    let more = |forwarder: usize| {
        let returned = switch.returned(forwarder);
        let (sent, _) = echo.counts();
        echo.wait_for_replies(
            &format!("replies through forwarder {forwarder}"),
            sent + WINDOW,
            RESUME,
        );
        assert!(
            switch.returned(forwarder) > returned,
            "nothing came through forwarder {forwarder}"
        );
    };
    more(1);
    switch.move_to(0);
    more(0);

    let total = echo.finish();
    println!("{total} payloads of {PAYLOAD} bytes came back once, in order and unchanged");

    drop(helper.stdin.take());
    let (status, stderr) = helper.wait_for_exit(SETTLE);
    assert!(status.success(), "{status}: {stderr}");
    assert_eq!(stderr, "");
    assert!(!socket.exists(), "the helper left its socket behind");
    // Far sooner than its idle timeout of 10 minutes.
    wait_for_remote("the relay to end", || relay.pids().is_empty());
    assert_eq!(server(), first_server, "the session's server was replaced");
    session.assert_lists_panes();
}
