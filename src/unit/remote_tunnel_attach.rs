//! A native window's preparation and recovery with the real binary, session, relay and helper, over a
//! stub `ssh`.
use super::remote_relay_process::{assert_session_answers, relays, wait_for};
use super::stub_ssh_host::{processes, StubHost};
use super::*;
use nix::{
    sys::signal::{kill, Signal},
    unistd::Pid,
};
use std::{
    net::{SocketAddr, UdpSocket},
    os::unix::net::UnixStream,
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Instant,
};
use yinz_client::remote_sessions::{prepare_remote, PreparedRemote, RemoteTarget};
use yinz_native_terminal::ForwardedWindow;
use yinz_test_support::{default_timeout, python_executable};
use yinz_tunnel::Identity;
use yinz_types::envs::EnvironmentVariables;

/// The relay's own limit without a client is 30 s.
const RELEASED_BY_THE_CLIENT: Duration = Duration::from_secs(20);

/// The answer of 0.1.0-alpha.45, which has no relay.
const NO_RELAY: &str = r#"relay() {
  cat >&2 <<'END'
error: unrecognized subcommand 'remote-relay'

Usage: yinz [OPTIONS] [COMMAND]

For more information, try '--help'.
END
  return 2
}"#;

/// The `ssh` calls of an attempt that ends with a tunnel.
pub(super) const TUNNELLED: [&str; 3] = ["bootstrap", "configuration", "relay"];

/// A session, and the `ssh` that reaches it.
pub(super) struct Host {
    stub: StubHost,
    session: Session,
}

impl std::ops::Deref for Host {
    type Target = StubHost;

    fn deref(&self) -> &StubHost {
        &self.stub
    }
}

impl Host {
    /// A host with a session, to whose name `ssh -G` gives `address`. Its relay listens on 127.0.0.1.
    fn new(address: &str) -> Self {
        let session = Session::new();
        session.success(&["attach", "--create-background", NAME]);
        session.wait_for_panes(false);
        Self::reaching(session, address)
    }

    /// The same for a session that runs already.
    pub(super) fn reaching(session: Session, address: &str) -> Self {
        let stub = StubHost::new(&session.command(), address);
        Self { stub, session }
    }

    /// Replace how the stub runs the relay command. `relay` is a shell function. It has to print
    /// nothing if the command reports no endpoint, as when the session missed its probe.
    fn relay(&self, function: &str) {
        fs::write(self.root().join("relay"), function).unwrap();
    }

    /// Report `port` in place of the relay's own, which goes to the file `port` in [`Self::root`]
    /// before a helper sends anything.
    pub(super) fn relay_behind(&self, port: u16) {
        self.relay(&format!(
            r#"relay() {{
  sh -c "$command" | {{
    read -r line || exit 1
    echo "$line" | sed 's/.*"port":\([0-9]*\).*/\1/' > "$dir/port.part"
    mv "$dir/port.part" "$dir/port"
    echo "$line" | sed 's/"port":[0-9]*/"port":{port}/'
    cat
  }}
}}"#
        ));
    }

    pub(super) fn prepare(&self, cancelled: &AtomicBool) -> anyhow::Result<PreparedRemote> {
        let deadline = Instant::now() + default_timeout();
        prepare_through(&self.root(), NAME, deadline, cancelled)
    }

    /// Prepare, and cancel it as soon as `begun`.
    fn prepare_until(&self, begun: impl Fn() -> bool + Sync) -> String {
        let cancelled = AtomicBool::new(false);
        let error = std::thread::scope(|scope| {
            let preparing = scope.spawn(|| self.prepare(&cancelled).map(drop));
            wait_for("the stage to begin", || begun() || preparing.is_finished());
            cancelled.store(true, Ordering::Release);
            preparing.join().unwrap().unwrap_err()
        });
        format!("{error:#}")
    }

    /// The latest attempt's one-time fingerprint.
    fn fingerprint(&self) -> String {
        self.fingerprints().pop().expect("no relay was started")
    }

    /// The local ends, which have a socket of this host in their arguments.
    fn helpers(&self) -> Vec<Pid> {
        StubHost::local_ends(&self.root().join("client"))
    }

    fn assert_no_local_end(&self) {
        assert_eq!(self.helpers(), []);
        let sockets: Vec<_> = fs::read_dir(self.root().join("client"))
            .map(|entries| entries.map(|entry| entry.unwrap().path()).collect())
            .unwrap_or_default();
        assert_eq!(sockets, Vec::<PathBuf>::new());
    }

    /// The relay is told that it is not needed, rather than left to its own limit. That counts from the
    /// relay's start, which a session that misses its probes puts off.
    fn assert_relay_released(&self, started: Instant) {
        let fingerprint = self.fingerprint();
        wait_for("the relay to exit", || relays(&fingerprint).is_empty());
        let mut took = started.elapsed();
        let missed = fs::metadata(self.root().join("missed"));
        if let Ok(missed) = missed.and_then(|missed| missed.modified()) {
            took = took.min(missed.elapsed().unwrap_or_default());
        }
        assert!(took < RELEASED_BY_THE_CLIENT, "{took:?}");
    }

    fn assert_session_remains(&self) {
        assert!(self.session.list_panes().is_some(), "the session is gone");
    }
}

/// Prepares as a native window with `remote_transport "quic"` does, over the stub in `root`.
fn prepare_through(
    root: &Path,
    name: &str,
    deadline: Instant,
    cancelled: &AtomicBool,
) -> anyhow::Result<PreparedRemote> {
    let env =
        EnvironmentVariables::from_data([("PATH".into(), root.to_str().unwrap().into())].into());
    prepare_remote(
        &root.join("sessions"),
        "box",
        RemoteTarget::Attach(name.into()),
        Some(yinz_client::remote_sessions::QuicTunnel {
            helper: &super::session_binary(),
            keep_alive: Default::default(),
        }),
        &env,
        deadline,
        cancelled,
    )
}

fn never() -> AtomicBool {
    AtomicBool::new(false)
}

#[test]
fn a_session_is_reached_through_the_tunnel_without_an_ssh_forward() {
    let host = Host::new("127.0.0.1");
    let prepared = host.prepare(&never()).unwrap();
    assert_eq!(host.kinds(), ["bootstrap", "configuration", "relay"]);
    assert_eq!(prepared.session().as_str(), NAME);
    assert_eq!(
        prepared.tunnel_contact().unwrap().1,
        Duration::from_millis(7500)
    );
    assert_eq!(host.helpers().len(), 1);
    assert_eq!(relays(&host.fingerprint()).len(), 1);
    // Both are open before either is used.
    let streams = [(); 2].map(|()| UnixStream::connect(prepared.socket()).unwrap());
    streams.into_iter().for_each(assert_session_answers);

    let released = Instant::now();
    drop(prepared);
    host.assert_no_local_end();
    host.assert_relay_released(released);
    host.assert_session_remains();
}

#[test]
fn blocked_udp_falls_back_to_ssh_and_releases_the_relay() {
    // The relay does not listen there, so nothing answers.
    let host = Host::new("127.0.0.2");
    let started = Instant::now();
    let prepared = host.prepare(&never()).unwrap();
    assert_eq!(
        host.kinds(),
        ["bootstrap", "configuration", "relay", "forward"]
    );
    host.assert_relay_released(started);
    assert_session_answers(UnixStream::connect(prepared.socket()).unwrap());
    drop(prepared);
    host.assert_no_local_end();
    host.assert_session_remains();
}

#[test]
fn a_host_without_the_relay_command_is_reached_over_ssh() {
    let host = Host::new("127.0.0.1");
    host.relay(NO_RELAY);
    let prepared = host.prepare(&never()).unwrap();
    assert_eq!(
        host.kinds(),
        ["bootstrap", "configuration", "relay", "forward"]
    );
    assert_session_answers(UnixStream::connect(prepared.socket()).unwrap());
    drop(prepared);
    host.assert_no_local_end();
    host.assert_session_remains();
}

#[test]
fn another_certificate_than_the_reported_one_is_an_error() {
    let host = Host::new("127.0.0.1");
    let other = Identity::generate().unwrap().fingerprint();
    host.relay(&format!(
        r#"relay() {{
  sh -c "$command" | {{
    read -r line || exit 1
    echo "$line" | sed 's/"fingerprint":"[0-9a-f]*"/"fingerprint":"{other}"/'
    cat
  }}
}}"#
    ));
    let started = Instant::now();
    let error = format!("{:#}", host.prepare(&never()).unwrap_err());
    assert!(
        error.contains("the QUIC tunnel to box at 127.0.0.1:") && error.contains("was refused"),
        "{error}"
    );
    assert_eq!(host.kinds(), ["bootstrap", "configuration", "relay"]);
    host.assert_no_local_end();
    host.assert_relay_released(started);
    host.assert_session_remains();
}

#[test]
fn cancelling_while_the_relay_starts_leaves_nothing() {
    let host = Host::new("127.0.0.1");
    // The relay runs, but its endpoint does not arrive.
    host.relay(
        r#"relay() {
  sh -c "$command" | { read -r line || exit 1; : > "$dir/held"; cat; }
}"#,
    );
    let held = host.root().join("held");
    let started = Instant::now();
    let error = host.prepare_until(|| held.exists());
    assert!(error.contains("Interrupted while starting up"), "{error}");
    assert_eq!(host.kinds(), ["bootstrap", "configuration", "relay"]);
    host.assert_no_local_end();
    host.assert_relay_released(started);
    host.assert_session_remains();
}

#[test]
fn cancelling_while_the_helper_connects_leaves_nothing() {
    // The helper tries for 3 s.
    let host = Host::new("127.0.0.2");
    let started = Instant::now();
    let error = host.prepare_until(|| !host.helpers().is_empty());
    assert!(error.contains("Interrupted while starting up"), "{error}");
    assert_eq!(host.kinds(), ["bootstrap", "configuration", "relay"]);
    host.assert_no_local_end();
    host.assert_relay_released(started);
    host.assert_session_remains();
}

/// The server is stopped while each of the next two remote commands runs for the first time, which
/// then misses its probe.
#[cfg(target_os = "linux")]
fn miss_the_next_probes(host: &Host) {
    let server = server_pid(&host.session).unwrap();
    for hook in ["bootstrap", "relay"] {
        let stall = format!(
            r#"relay() {{
  [ -e "$dir/{hook}" ] || {{ sh -c "$command"; return; }}
  rm "$dir/{hook}"
  kill -STOP {server}
  sh -c "$command"
  status=$?
  kill -CONT {server}
  return $status
}}"#
        );
        fs::write(host.root().join(hook), stall).unwrap();
    }
}

/// Both commands were refused, at least once.
#[cfg(target_os = "linux")]
fn assert_probes_missed(host: &Host) {
    for hook in ["bootstrap", "relay"] {
        assert!(!host.root().join(hook).exists(), "{hook}");
    }
    let missed = fs::read_to_string(host.root().join("missed")).unwrap();
    let refusals = missed.matches("is unresponsive; refusing to replace it");
    assert!(refusals.count() >= 2, "{missed}");
}

/// The other tests here compare the `ssh` calls of one attempt, on a host that can stall at any time.
#[cfg(target_os = "linux")]
#[test]
fn a_missed_probe_neither_fails_a_preparation_nor_adds_an_ssh_call() {
    let host = Host::new("127.0.0.1");
    miss_the_next_probes(&host);
    let prepared = host.prepare(&never()).unwrap();
    assert_probes_missed(&host);
    assert_eq!(host.kinds(), TUNNELLED);
    drop(prepared);
    host.assert_no_local_end();
}

/// Passes datagrams between a helper and the relay until the path is cut.
struct UdpPath {
    socket: Arc<UdpSocket>,
    cut: Arc<AtomicBool>,
    closed: Arc<AtomicBool>,
    pump: Option<std::thread::JoinHandle<()>>,
}

impl UdpPath {
    /// The relay's port is in the file `port` before a helper sends anything.
    fn new(port: PathBuf) -> Self {
        let socket = Arc::new(UdpSocket::bind("127.0.0.1:0").unwrap());
        let (cut, closed) = (Arc::new(never()), Arc::new(never()));
        let pump = std::thread::spawn({
            let (socket, cut, closed) = (socket.clone(), cut.clone(), closed.clone());
            move || {
                let mut relay = None;
                let mut helper = None;
                let mut datagram = [0; 65536];
                loop {
                    let received = socket.recv_from(&mut datagram);
                    if closed.load(Ordering::Acquire) {
                        return;
                    }
                    // An end that has gone can be reported here. QUIC repeats what is lost.
                    let Ok((len, from)) = received else { continue };
                    let relay = *relay.get_or_insert_with(|| {
                        let port = fs::read_to_string(&port).unwrap();
                        SocketAddr::from(([127, 0, 0, 1], port.trim().parse().unwrap()))
                    });
                    let to = if from == relay {
                        helper
                    } else {
                        helper = Some(from);
                        Some(relay)
                    };
                    if let Some(to) = to
                        && !cut.load(Ordering::Acquire)
                    {
                        let _ = socket.send_to(&datagram[..len], to);
                    }
                }
            }
        });
        Self {
            socket,
            cut,
            closed,
            pump: Some(pump),
        }
    }

    fn port(&self) -> u16 {
        self.socket.local_addr().unwrap().port()
    }

    fn set_cut(&self, cut: bool) {
        self.cut.store(cut, Ordering::Release);
    }
}

impl Drop for UdpPath {
    fn drop(&mut self) {
        self.closed.store(true, Ordering::Release);
        let _ = self
            .socket
            .send_to(b"closed", self.socket.local_addr().unwrap());
        if let Some(pump) = self.pump.take() {
            let _ = pump.join();
        }
    }
}

/// Appends what its terminal receives to a file.
const RECORDER: &str = r#"import os, sys, tty
tty.setraw(0)
record = os.open(sys.argv[1], os.O_WRONLY | os.O_CREAT | os.O_APPEND)
os.write(1, b"RECORDING\r\n")
while data := os.read(0, 1024):
    os.write(record, data)
"#;

/// The real window and both tunnel processes use the default 5 s keep-alive.
#[test]
fn quic_window_delivers_input_typed_during_a_cut_once_and_in_order() {
    let session = Session::new();
    let root = session.0.path().to_path_buf();
    let (script, record) = (root.join("record.py"), root.join("typed"));
    fs::write(&script, RECORDER).unwrap();
    session.success(&[
        "--layout-string",
        &format!(
            "layout {{ pane command={:?} {{ args {script:?} {record:?}; }}; }}",
            python_executable()
        ),
        "attach",
        "--create-background",
        NAME,
    ]);
    session.wait_for_panes(false);

    let host = Host::reaching(session, "127.0.0.1");
    let port = host.root().join("port");
    let path = UdpPath::new(port.clone());
    host.relay_behind(path.port());
    let prepared = host.prepare(&never()).unwrap();
    assert_eq!(host.kinds(), ["bootstrap", "configuration", "relay"]);

    let mut window = ForwardedWindow::start_remote(
        yinz_cli::args::CliArgs {
            config: Some(root.join("config.kdl")),
            config_dir: Some(root.join("config")),
            data_dir: Some(root.join("data")),
            ..Default::default()
        },
        yinz_cli::args::TerminalArgs {
            rows: Some(16),
            cols: Some(60),
            ..Default::default()
        },
        "box".into(),
        Box::new(move |_, _| Ok(prepared)),
        Some(Arc::new(|_, _, _| {
            Err(anyhow::anyhow!("the window tried to reconnect"))
        })),
        default_timeout(),
    )
    .unwrap();
    let pump =
        |window: &mut ForwardedWindow, what: &str, done: &dyn Fn(&ForwardedWindow) -> bool| {
            window.pump_until(what, default_timeout(), done).unwrap();
        };
    let typed = || fs::read_to_string(&record).unwrap_or_default();
    let type_keys = |window: &mut ForwardedWindow, keys: &str| {
        for key in keys.chars() {
            window.key(&key.to_string()).unwrap();
        }
    };
    pump(&mut window, "the recorder", &|window| {
        window.shows("RECORDING")
    });
    assert!(window.render_compression());
    let socket = window.forward_socket();
    type_keys(&mut window, "abc");
    pump(&mut window, "input before the cut", &|_| typed() == "abc");

    path.set_cut(true);
    type_keys(&mut window, "defg");
    pump(&mut window, "lost contact", &|window| {
        window.out_of_contact()
    });
    type_keys(&mut window, "hijklm");
    assert_eq!(typed(), "abc");

    path.set_cut(false);
    type_keys(&mut window, "nopq");
    pump(&mut window, "restored contact", &|window| {
        !window.out_of_contact() && typed().len() >= 17
    });
    // Whatever arrived twice would come before this.
    type_keys(&mut window, "z");
    pump(&mut window, "the last key", &|_| typed().ends_with('z'));
    assert_eq!(typed(), "abcdefghijklmnopqz");
    assert!(!window.recovering());
    assert_eq!(window.recovery_attempts(), 0);
    assert_eq!(window.forward_socket(), socket);
    assert!(window.render_compression());
    drop(window);
    host.assert_no_local_end();
}

/// The production window without a surface, attached over QUIC to a pane that shows what is typed. It
/// prepares its first attachment and every replacement as the launcher does.
struct AttachedWindow {
    window: ForwardedWindow,
    host: Host,
    server: Option<i32>,
    typed: String,
}

impl AttachedWindow {
    fn open() -> Self {
        let session = Session::new();
        session.success(&[
            "--layout-string",
            r#"layout { pane command="/bin/sh" { args "-c" "echo READY; exec cat"; }; }"#,
            "attach",
            "--create-background",
            NAME,
        ]);
        Self::attach(session, 60)
    }

    fn attach(session: Session, cols: u16) -> Self {
        session.wait_for_panes(false);
        let host = Host::reaching(session, "127.0.0.1");
        let directory = |name: &str| Some(host.session.0.path().join(name));
        let (launch, recovery) = (host.root(), host.root());
        let window = ForwardedWindow::start_remote(
            yinz_cli::args::CliArgs {
                config: directory("config.kdl"),
                config_dir: directory("config"),
                data_dir: directory("data"),
                ..Default::default()
            },
            yinz_cli::args::TerminalArgs {
                rows: Some(16),
                cols: Some(cols),
                ..Default::default()
            },
            "box".into(),
            Box::new(move |cancelled, _| {
                prepare_through(&launch, NAME, Instant::now() + default_timeout(), cancelled)
            }),
            Some(Arc::new(move |name, cancelled, deadline| {
                prepare_through(&recovery, name, deadline, cancelled)
            })),
            default_timeout(),
        )
        .unwrap();
        let server = server_pid(&host.session);
        let mut attached = Self {
            window,
            host,
            server,
            typed: String::new(),
        };
        attached.pump("the pane", |window| window.shows("READY"));
        assert!(attached.window.render_compression());
        attached.type_key('a');
        assert_eq!(attached.host.kinds(), TUNNELLED);
        attached
    }

    fn pump(&mut self, what: &str, done: impl FnMut(&ForwardedWindow) -> bool) {
        self.window
            .pump_until(what, default_timeout(), done)
            .unwrap_or_else(|err| {
                panic!(
                    "{err:#}\nbar count and QUIC tooltip request: {:?}\n{}",
                    self.window
                        .state()
                        .navigation()
                        .map(|nav| (nav.bars.len(), nav.quic_tooltip)),
                    self.window.applied_rows().join("\n"),
                )
            });
    }

    /// The pane still has everything typed before.
    fn type_key(&mut self, key: char) {
        self.window.key(&key.to_string()).unwrap();
        self.typed.push(key);
        let typed = self.typed.clone();
        self.pump("the typed text", |window| window.shows(&typed));
    }

    /// End the attachment with `lose`, and wait until the window has another one to the same
    /// session, after one attempt that ran `expected`. Nothing of the old one is left here.
    fn recovers_from(&mut self, lose: impl FnOnce(&Host), expected: &[&str]) {
        let lost = self.window.forward_socket().unwrap();
        let before = self.host.kinds().len();
        lose(&self.host);
        self.pump("the recovery", |window| {
            !window.recovering()
                && window
                    .forward_socket()
                    .is_some_and(|current| current != lost)
        });
        assert_eq!(self.host.kinds()[before..], *expected);
        assert_eq!(self.window.render_compression(), expected == TUNNELLED);
        // Released on a thread of its own.
        wait_for("the lost local end to be released", || {
            !lost.exists() && self.host.helpers().len() == 1
        });
        assert_eq!(server_pid(&self.host.session), self.server);
        assert!(self.window.shows("READY"));
        self.type_key(char::from(b'a' + self.typed.len() as u8));
    }

    /// No bootstrap could have created a session, and there is only the one.
    fn close(self) {
        let calls = self.host.calls();
        for call in calls
            .iter()
            .filter(|call| call.contains("'remote-session'"))
        {
            assert!(
                !call.contains("'--create'") && !call.contains("'--new'"),
                "{call}"
            );
        }
        let listed = self.host.session.success(&["list-sessions", "--short"]);
        assert_eq!(String::from_utf8(listed.stdout).unwrap().trim(), NAME);
        drop(self.window);
        self.host.assert_no_local_end();
        self.host.assert_session_remains();
    }
}

/// The helper measures a real QUIC connection. The two runners request updates independently,
/// and the packet count changes even if the pointer stays on the same cell.
#[test]
fn quic_stats_refresh_while_hovering_each_globe() {
    let session = Session::new();
    // Keep both bars on the base grid, where the display-free window reads cell text.
    fs::write(
        session.0.path().join("config.kdl"),
        r#"
        detachable_panes false
        load_plugins clear-defaults=true
        mouse_hover_bars true
        mouse_hover_plugins true
        plugin_text_sizes { "yinz:tab-bar" "normal"; "yinz:compact-bar" "normal"; }
    "#,
    )
    .unwrap();
    session.success(&[
        "--layout-string",
        r#"layout {
            pane size=1 borderless=true { plugin location="yinz:tab-bar"; }
            pane command="/bin/sh" { args "-c" "echo READY; exec cat"; }
            pane size=1 borderless=true { plugin location="yinz:compact-bar"; }
        }"#,
        "attach",
        "--create-background",
        NAME,
    ]);
    let mut attached = AttachedWindow::attach(session, 120);
    let ready = |w: &ForwardedWindow| {
        w.state()
            .navigation()
            .is_some_and(|nav| nav.bars.len() == 2 && !nav.quic_tooltip)
            && w.applied_rows()
                .iter()
                .filter(|line| line.contains('🌐'))
                .count()
                == 2
    };
    attached.pump("both globes", ready);
    let rows = attached.window.applied_rows();
    for (row, line) in rows.iter().enumerate() {
        let Some(col) = line.chars().position(|ch| ch == '🌐') else {
            continue;
        };
        attached.window.pointer(row, col).unwrap();
        let sent = |w: &ForwardedWindow| {
            let rows = w.applied_rows();
            let line = &rows[row];
            if !line.contains("QUIC · RTT ")
                || !line.contains(" ms (min ")
                || !line.contains(" · loss ")
                || !line.contains("echo prediction off")
            {
                return None;
            }
            let (_, counts) = line.split_once("% (")?;
            let (_, sent) = counts.split_once('/')?;
            sent.split_once(')')?.0.parse::<u64>().ok()
        };
        attached.pump("QUIC statistics", |w| sent(w).is_some());
        let first = sent(&attached.window).unwrap();
        assert!(first > 0);
        attached.pump("a newer packet count", |w| {
            sent(w).is_some_and(|next| next > first)
        });
        assert_eq!(
            attached
                .window
                .applied_rows()
                .iter()
                .filter(|row| row.contains("RTT "))
                .count(),
            1
        );
        attached.window.pointer(5, 10).unwrap();
        attached.pump("the end of the hover", |w| ready(w) && !w.shows("RTT "));
    }
    attached.close();
}

/// The session may still list the client of the killed helper, because its relay waits for it.
#[test]
fn a_window_recovers_through_a_new_tunnel_after_its_helper_is_killed() {
    let mut attached = AttachedWindow::open();
    attached.recovers_from(
        |host| {
            let helpers = host.helpers();
            assert_eq!(helpers.len(), 1);
            kill(helpers[0], Signal::SIGKILL).unwrap();
        },
        &TUNNELLED,
    );
    attached.close();
}

fn stop_relay(host: &Host) {
    let fingerprint = host.fingerprint();
    // Its launcher has the same arguments and exits once the client keeps the relay.
    wait_for("the relay to be on its own", || {
        relays(&fingerprint).len() == 1
    });
    kill(relays(&fingerprint)[0], Signal::SIGTERM).unwrap();
}

#[test]
fn a_window_recovers_through_a_new_tunnel_after_its_relay_is_stopped() {
    let mut attached = AttachedWindow::open();
    let stopped = attached.host.fingerprint();
    attached.recovers_from(stop_relay, &TUNNELLED);
    wait_for("the stopped relay to exit", || relays(&stopped).is_empty());
    attached.close();
}

/// Each attempt tries the configured transport first, whatever the last one ended with.
#[test]
fn quic_window_recovers_over_ssh_without_a_relay_and_returns_to_a_tunnel() {
    let mut attached = AttachedWindow::open();
    attached.host.relay(NO_RELAY);
    attached.recovers_from(
        stop_relay,
        &["bootstrap", "configuration", "relay", "forward"],
    );
    attached.recovers_from(
        |host| {
            fs::remove_file(host.root().join("relay")).unwrap();
            let script = host.forwarder();
            let forwards = processes(|arg| arg == script);
            assert_eq!(forwards.len(), 1);
            kill(forwards[0], Signal::SIGKILL).unwrap();
        },
        &TUNNELLED,
    );
    attached.close();
}

/// The window needs no second attempt.
#[cfg(target_os = "linux")]
#[test]
fn a_missed_probe_during_a_recovery_adds_no_ssh_call() {
    let mut attached = AttachedWindow::open();
    attached.recovers_from(
        |host| {
            miss_the_next_probes(host);
            stop_relay(host);
        },
        &TUNNELLED,
    );
    assert_probes_missed(&attached.host);
    attached.close();
}
