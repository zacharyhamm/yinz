//! The real `yinz remote-tunnel` process against a relay in this one: what only a process shows.
//! `yinz-tunnel` tests what the helper does with its connections.

#![forbid(unsafe_code)]

use nix::{
    sys::signal::{kill, Signal},
    unistd::Pid,
};
use std::{
    io::{BufRead, BufReader, ErrorKind, Read, Write},
    net::{Ipv4Addr, SocketAddr, UdpSocket},
    os::unix::{fs::PermissionsExt, net::UnixStream},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command, Stdio},
    sync::mpsc as std_mpsc,
};
use tokio::sync::mpsc;
use yinz_test_support::{default_timeout, Watched};
use yinz_tunnel::{server, Fingerprint, Identity};

/// Set for the process that owns the helper in the parent death test: its socket.
const OWNED_SOCKET: &str = "YINZ_TEST_TUNNEL_SOCKET";
const OWNED_RELAY: &str = "YINZ_TEST_TUNNEL_RELAY";
const OWNED_PIN: &str = "YINZ_TEST_TUNNEL_PIN";
const OWNED_PID_LINE: &str = "helper-pid ";

enum Order {
    Close,
    /// Stop the relay's only thread until the sender is used or dropped.
    Block(std_mpsc::Receiver<()>),
}

/// A relay for one client that echoes every stream.
struct Relay {
    address: SocketAddr,
    pin: Fingerprint,
    orders: mpsc::UnboundedSender<Order>,
    /// Why the connection ended.
    closed: Watched<Option<String>>,
}

impl Relay {
    fn start(client: Fingerprint) -> Self {
        let identity = Identity::generate().unwrap();
        let pin = identity.fingerprint();
        let (orders, mut received) = mpsc::unbounded_channel();
        let (address, bound) = std_mpsc::channel();
        let closed = Watched::new(None);
        let ended = closed.clone();
        std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(async {
                let endpoint = server((Ipv4Addr::LOCALHOST, 0).into(), identity, client).unwrap();
                address.send(endpoint.local_addr().unwrap()).unwrap();
                let connection = match endpoint.accept().await.unwrap().await {
                    Ok(connection) => connection,
                    Err(error) => {
                        *ended.lock() = Some(error.to_string());
                        endpoint.wait_idle().await;
                        return;
                    },
                };
                let reason = loop {
                    tokio::select! {
                        order = received.recv() => match order {
                            Some(Order::Close) => connection.close(7u32.into(), b"session ended"),
                            Some(Order::Block(until)) => drop(until.recv()),
                            // The test is over.
                            None => return,
                        },
                        stream = connection.accept_bi() => match stream {
                            Ok((mut send, mut recv)) => {
                                tokio::spawn(async move {
                                    tokio::io::copy(&mut recv, &mut send).await.unwrap();
                                    send.finish().unwrap();
                                });
                            },
                            Err(error) => break error,
                        },
                    }
                };
                *ended.lock() = Some(reason.to_string());
                endpoint.wait_idle().await;
            });
        });
        Self {
            address: bound.recv().unwrap(),
            pin,
            orders,
            closed,
        }
    }

    fn order(&self, order: Order) {
        assert!(self.orders.send(order).is_ok(), "the relay has ended");
    }

    /// The helper closed the connection. It was not lost, and the relay did not end it.
    fn assert_closed_by_helper(&self) {
        let reason = self.closed.wait_until(
            "the relay to see the connection close",
            default_timeout(),
            Clone::clone,
        );
        assert!(reason.starts_with("closed by peer"), "{reason}");
    }
}

#[derive(Clone, Debug, Default)]
struct Output {
    lines: Vec<String>,
    ended: bool,
}

fn collect(pipe: impl Read + Send + 'static) -> Watched<Output> {
    let output = Watched::new(Output::default());
    let collected = output.clone();
    std::thread::spawn(move || {
        for line in BufReader::new(pipe).lines() {
            collected.lock().lines.push(line.unwrap());
        }
        collected.lock().ended = true;
    });
    output
}

/// A child process, killed with the test if it is still running.
struct Process {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: Watched<Output>,
    stderr: Watched<Output>,
}

fn write_helper_input(stdin: &mut ChildStdin, input: &str) {
    // A helper that rejects an oversized identity can exit before the write
    // finishes. Its exit code and output still have to pass the caller's checks.
    if let Err(error) = stdin.write_all(input.as_bytes()) {
        assert_eq!(error.kind(), ErrorKind::BrokenPipe, "{error}");
    }
}

#[test]
fn reporting_an_early_exit_does_not_depend_on_pipe_capacity() {
    let mut child = Command::new("/usr/bin/true")
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    assert!(child.wait().unwrap().success());
    write_helper_input(&mut stdin, "unread input");
}

impl Process {
    /// Starts `command` and writes `input`. Its stdin stays open.
    fn start(command: &mut Command, input: &str) -> Self {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        write_helper_input(&mut stdin, input);
        Self {
            stdin: Some(stdin),
            stdout: collect(child.stdout.take().unwrap()),
            stderr: collect(child.stderr.take().unwrap()),
            child,
        }
    }

    fn wait_for_line(&self, wanted: &str) {
        let stderr = self.stderr.clone();
        self.stdout.wait_until_described(
            wanted,
            default_timeout(),
            |output| output.lines.iter().any(|line| line == wanted).then_some(()),
            |output| format!("{output:?}, stderr {:?}", stderr.get()),
        );
    }

    /// Waits for the process to end. Returns its exit code, stdout and stderr.
    fn finish(mut self) -> (Option<i32>, Vec<String>, String) {
        let [stdout, stderr] = [&self.stdout, &self.stderr].map(|output| {
            output.wait_until_described(
                "the process to close its output",
                default_timeout(),
                |output| output.ended.then(|| output.lines.clone()),
                |output| format!("{output:?}"),
            )
        });
        let status = self.child.wait().unwrap();
        (status.code(), stdout, stderr.join("\n"))
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        // Both fail only if the process has already ended.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

struct Fixture {
    _dir: tempfile::TempDir,
    socket: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        // The command creates the last directory itself.
        let socket = dir
            .path()
            .canonicalize()
            .unwrap()
            .join("client/tunnel.sock");
        Self { _dir: dir, socket }
    }
}

fn helper(relay: SocketAddr, pin: &str, socket: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_yinz"));
    let home = socket.parent().unwrap().parent().unwrap();
    command
        .args(["remote-tunnel", "--relay", &relay.to_string()])
        .args(["--relay-fingerprint", pin, "--socket"])
        .arg(socket)
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home)
        .env("YINZ_SOCKET_DIR", home)
        .env_remove("YINZ_PANE_REF")
        .env_remove(yinz_runtime::envs::SESSION_DATA_DIR_ENV_KEY);
    command
}

/// A helper that has reported ready.
fn ready() -> (Fixture, Relay, Process) {
    let fixture = Fixture::new();
    let identity = Identity::generate().unwrap();
    let relay = Relay::start(identity.fingerprint());
    let process = Process::start(
        &mut helper(relay.address, &relay.pin.to_string(), &fixture.socket),
        &format!("{}\n", identity.to_secret_line()),
    );
    process.wait_for_line("ready");
    (fixture, relay, process)
}

fn assert_stopped_cleanly(fixture: &Fixture, relay: &Relay, process: Process, what: &str) {
    let (code, stdout, stderr) = process.finish();
    assert_eq!(code, Some(0), "{what}: {stderr}");
    assert_eq!(stdout, ["ready"], "{what}");
    assert_eq!(stderr, "", "{what}");
    assert!(!fixture.socket.exists(), "{what}");
    relay.assert_closed_by_helper();
}

#[test]
fn the_socket_reaches_the_relay_until_stdin_ends() {
    let (fixture, relay, mut process) = ready();
    let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&fixture.socket), 0o600);
    assert_eq!(mode(fixture.socket.parent().unwrap()), 0o700);

    let mut client = UnixStream::connect(&fixture.socket).unwrap();
    client.set_read_timeout(Some(default_timeout())).unwrap();
    client.write_all(b"through the tunnel").unwrap();
    client.shutdown(std::net::Shutdown::Write).unwrap();
    let mut echoed = String::new();
    client.read_to_string(&mut echoed).unwrap();
    assert_eq!(echoed, "through the tunnel");

    // Input after the identity means nothing.
    process
        .stdin
        .as_mut()
        .unwrap()
        .write_all(b"ignored\n")
        .unwrap();
    drop(process.stdin.take());
    assert_stopped_cleanly(&fixture, &relay, process, "stdin EOF");
}

#[test]
fn termination_signals_clean_up_like_the_end_of_stdin() {
    for signal in [Signal::SIGTERM, Signal::SIGINT, Signal::SIGHUP] {
        let (fixture, relay, process) = ready();
        kill(Pid::from_raw(process.child.id() as i32), signal).unwrap();
        assert_stopped_cleanly(&fixture, &relay, process, signal.as_str());
    }
}

/// Not a test by itself: `the_helper_ends_with_a_parent_that_was_killed` runs it in a process that
/// owns a helper and never ends. It passes the identity on from its own stdin.
#[test]
fn owner_of_a_helper() {
    let Some(socket) = std::env::var_os(OWNED_SOCKET) else {
        return;
    };
    let var = |name| std::env::var(name).unwrap();
    let mut identity = String::new();
    std::io::stdin().read_line(&mut identity).unwrap();
    let mut child = helper(
        var(OWNED_RELAY).parse().unwrap(),
        &var(OWNED_PIN),
        Path::new(&socket),
    )
    .stdin(Stdio::piped())
    .spawn()
    .unwrap();
    println!("\n{OWNED_PID_LINE}{}", child.id());
    // Taken, because `wait` would close it. Only a signal ends this process, and the pipe with it.
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(identity.as_bytes()).unwrap();
    child.wait().unwrap();
}

/// Kills an orphan that a failed test would leave behind.
struct Orphan(Option<Pid>);

impl Drop for Orphan {
    fn drop(&mut self) {
        if let Some(pid) = self.0 {
            let _ = kill(pid, Signal::SIGKILL);
        }
    }
}

#[test]
fn the_helper_ends_with_a_parent_that_was_killed() {
    let fixture = Fixture::new();
    let identity = Identity::generate().unwrap();
    let relay = Relay::start(identity.fingerprint());
    let mut owner = Process::start(
        Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "owner_of_a_helper", "--nocapture"])
            .env(OWNED_SOCKET, &fixture.socket)
            .env(OWNED_RELAY, relay.address.to_string())
            .env(OWNED_PIN, relay.pin.to_string()),
        &format!("{}\n", identity.to_secret_line()),
    );
    let pid = owner.stdout.wait_until_described(
        "the owner to start the helper",
        default_timeout(),
        |output| {
            let pid = |line: &String| line.strip_prefix(OWNED_PID_LINE)?.parse().ok();
            output.lines.iter().find_map(pid)
        },
        |output| format!("{output:?}"),
    );
    let mut orphan = Orphan(Some(Pid::from_raw(pid)));
    owner.wait_for_line("ready");
    assert!(fixture.socket.exists());

    owner.child.kill().unwrap();
    relay.assert_closed_by_helper();
    // The helper shares the owner's output, so that ends only when both have.
    let (code, _, stderr) = owner.finish();
    orphan.0 = None;
    assert_eq!(code, None, "the owner was not killed");
    assert_eq!(stderr, "");
    assert!(!fixture.socket.exists());
}

#[test]
fn a_relay_that_closes_ends_the_helper_with_the_reason_on_stderr() {
    let (fixture, relay, process) = ready();
    relay.order(Order::Close);
    let (code, stdout, stderr) = process.finish();
    assert_eq!(code, Some(1), "{stderr}");
    assert_eq!(stdout, ["ready"]);
    assert!(stderr.starts_with("Error: "), "{stderr}");
    assert_eq!(stderr.matches("Error: ").count(), 1, "{stderr}");
    assert!(stderr.contains("session ended"), "{stderr}");
    assert!(!fixture.socket.exists());
}

#[test]
fn an_unreachable_port_fails_without_becoming_ready() {
    let fixture = Fixture::new();
    // A closed port can be reused by a concurrent relay during the handshake.
    let silent = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let address = silent.local_addr().unwrap();
    let identity = Identity::generate().unwrap();
    let process = Process::start(
        &mut helper(
            address,
            &identity.fingerprint().to_string(),
            &fixture.socket,
        ),
        &format!("{}\n", identity.to_secret_line()),
    );
    let (code, stdout, stderr) = process.finish();
    assert_eq!(code, Some(1), "{stderr}");
    assert_eq!(stdout, ["unreachable"]);
    // A datagram must have reached the socket we kept silent.
    silent.set_nonblocking(true).unwrap();
    assert!(silent.recv(&mut [0; 2048]).unwrap() > 0);
    assert!(
        stderr.starts_with(&format!("Error: The relay at {address} did not answer")),
        "{stderr}"
    );
    assert!(!fixture.socket.exists());
}

/// Either side may be the one that finds the wrong certificate. Neither looks like a relay that did
/// not answer, after which the parent would fall back.
#[test]
fn a_certificate_that_either_side_rejects_is_refused_and_not_unreachable() {
    for (wrong_relay, expected) in [
        (true, "TLS rejected the relay"),
        (false, "rejected this client's TLS certificate"),
    ] {
        let fixture = Fixture::new();
        let identity = Identity::generate().unwrap();
        let stranger = Identity::generate().unwrap().fingerprint();
        let (client, pin) = if wrong_relay {
            (identity.fingerprint(), Some(stranger))
        } else {
            (stranger, None)
        };
        let relay = Relay::start(client);
        let pin = pin.unwrap_or(relay.pin).to_string();
        let process = Process::start(
            &mut helper(relay.address, &pin, &fixture.socket),
            &format!("{}\n", identity.to_secret_line()),
        );
        let (code, stdout, stderr) = process.finish();
        assert_eq!(code, Some(1), "{stderr}");
        assert_eq!(stdout, ["refused"], "{stderr}");
        assert!(stderr.contains(expected), "{stderr}");
        assert!(!fixture.socket.exists());
    }
}

/// Takes a little more than three seconds, which is how long contact has to be missing.
#[test]
fn a_silent_relay_is_reported_and_so_is_its_return() {
    let (fixture, relay, mut process) = ready();
    let (release, until) = std_mpsc::channel();
    relay.order(Order::Block(until));
    process.wait_for_line("contact-lost");
    release.send(()).unwrap();
    process.wait_for_line("contact-restored");

    drop(process.stdin.take());
    let (code, stdout, stderr) = process.finish();
    assert_eq!(code, Some(0), "{stderr}");
    assert_eq!(stdout, ["ready", "contact-lost", "contact-restored"]);
    assert_eq!(stderr, "");
    assert!(!fixture.socket.exists());
}

#[test]
fn a_tunnel_can_report_the_time_of_restoration_to_its_parent() {
    use std::time::{Duration, SystemTime};
    use yinz_process::ssh::TUNNEL_REPORT_TIME;

    let fixture = Fixture::new();
    let identity = Identity::generate().unwrap();
    let relay = Relay::start(identity.fingerprint());
    let mut process = Process::start(
        helper(relay.address, &relay.pin.to_string(), &fixture.socket).env(TUNNEL_REPORT_TIME, "1"),
        &format!("{}\n", identity.to_secret_line()),
    );
    process.wait_for_line("ready");
    let (release, until) = std_mpsc::channel();
    relay.order(Order::Block(until));
    process.wait_for_line("contact-lost");
    let start = SystemTime::now();
    release.send(()).unwrap();
    let line = process
        .stdout
        .wait_until("timed restoration", default_timeout(), |out| {
            out.lines.get(2).cloned()
        });
    let fields: Vec<_> = line.split_whitespace().collect();
    assert_eq!(fields.len(), 3, "{line}");
    assert_eq!(fields[0], "contact-restored");
    let wall = SystemTime::UNIX_EPOCH + Duration::from_nanos(fields[1].parse().unwrap());
    assert!((start..=SystemTime::now()).contains(&wall));
    assert!(fields[2].parse::<u64>().is_ok());
    drop(process.stdin.take());
    let (code, _, stderr) = process.finish();
    assert_eq!(code, Some(0), "{stderr}");
}

#[test]
fn an_incomplete_identity_fails_without_repeating_it() {
    let identity = Identity::generate().unwrap();
    let line = identity.to_secret_line();
    let pin = identity.fingerprint().to_string();
    let (certificate, key) = line.split_once(' ').unwrap();
    for input in [
        String::new(),
        // Everything but the line ending.
        line.clone(),
        format!("{key}\n"),
        format!("{certificate} x{key}\n"),
        // Longer than any identity.
        format!("{certificate} {}\n", key.repeat(200)),
    ] {
        let fixture = Fixture::new();
        let address = SocketAddr::from((Ipv4Addr::LOCALHOST, 1));
        let mut process = Process::start(&mut helper(address, &pin, &fixture.socket), &input);
        drop(process.stdin.take());
        let (code, stdout, stderr) = process.finish();
        assert_eq!(code, Some(1), "{stderr}");
        assert_eq!(stdout, Vec::<String>::new());
        assert!(stderr.contains("tunnel identity"), "{stderr}");
        assert!(!stderr.contains(&key[..16]), "{stderr}");
        assert!(!fixture.socket.exists());
    }
}
