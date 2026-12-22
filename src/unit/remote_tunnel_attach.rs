//! A native window's preparation with the real binary, session, relay and helper. A stub `ssh` runs
//! the remote commands on this machine and serves `-L` itself.
use super::remote_relay_process::{assert_session_answers, processes, relays, wait_for};
use super::*;
use nix::unistd::Pid;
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
use yinz_test_support::{default_timeout, python_executable, write_warm_script};
use yinz_tunnel::Identity;
use yinz_types::envs::EnvironmentVariables;

/// The relay's own limit without a client is 30 s.
const RELEASED_BY_THE_CLIENT: Duration = Duration::from_secs(20);

/// A session, and the `ssh` that reaches it.
struct Host {
    session: Session,
    dir: tempfile::TempDir,
}

impl Host {
    /// A host whose relay listens on 127.0.0.1 and to whose name `ssh -G` gives `address`.
    fn new(address: &str) -> Self {
        let session = Session::new();
        session.success(&["attach", "--create-background", NAME]);
        session.wait_for_panes(false);
        Self::reaching(session, address)
    }

    /// The same for a session that runs already.
    fn reaching(session: Session, address: &str) -> Self {
        // Short enough for the client's sockets.
        let dir = tempfile::Builder::new()
            .prefix("yta-")
            .tempdir_in("/tmp")
            .unwrap();
        let host = Self { session, dir };
        let root = host.root();
        let quote = |text: &std::ffi::OsStr| format!("'{}'", text.to_str().unwrap());

        // The remote `yinz`, in the session's environment.
        let command = host.session.command();
        let mut far = String::from("exec env -i SSH_CONNECTION='127.0.0.1 50000 127.0.0.1 22'");
        for (key, value) in command.get_envs() {
            far.push_str(&format!(
                " {}={}",
                key.to_str().unwrap(),
                quote(value.unwrap())
            ));
        }
        far.push_str(&format!(" {}", quote(command.get_program())));
        for arg in command.get_args() {
            far.push_str(&format!(" {}", quote(arg)));
        }
        fs::create_dir(root.join("far")).unwrap();
        write_warm_script(&root.join("far/yinz"), &format!("{far} \"$@\""));

        fs::write(
            root.join("forward.py"),
            r#"
import socket, sys, threading
local, remote = sys.argv[1].split(":", 1)
def pump(source, sink):
    try:
        while data := source.recv(65536):
            sink.sendall(data)
        sink.shutdown(socket.SHUT_WR)
    except OSError:
        pass
listener = socket.socket(socket.AF_UNIX)
listener.bind(local)
listener.listen()
while True:
    near = listener.accept()[0]
    far = socket.socket(socket.AF_UNIX)
    far.connect(remote)
    for ends in [(near, far), (far, near)]:
        threading.Thread(target=pump, args=ends, daemon=True).start()
"#,
        )
        .unwrap();
        // As with sshd, the remote command outlives a killed `ssh` and only sees its input end.
        write_warm_script(
            &root.join("ssh"),
            &format!(
                r#"PATH='{root}/far':/usr/bin:/bin
dir='{root}'
printf '%s\n' "$*" >> "$dir/calls"
case " $* " in
  *" -G "*) printf 'hostname {address}\naddressfamily any\n'; exit ;;
  *" -L "*)
    while [ "$1" != -L ]; do shift; done
    exec '{python}' "$dir/forward.py" "$2" ;;
esac
for command; do :; done
relay() {{ sh -c "$command"; }}
case "$command" in
  *"'remote-relay'"*) [ ! -e "$dir/relay" ] || . "$dir/relay" ;;
esac
# A background job's own input is /dev/null.
exec 3<&0
relay <&3 3<&- &
wait $!"#,
                root = root.display(),
                python = python_executable(),
            ),
        );
        host
    }

    /// Replace how the stub runs the relay command. `relay` is a shell function.
    fn relay(&self, function: &str) {
        fs::write(self.root().join("relay"), function).unwrap();
    }

    fn root(&self) -> PathBuf {
        self.dir.path().canonicalize().unwrap()
    }

    fn prepare(&self, cancelled: &AtomicBool) -> anyhow::Result<PreparedRemote> {
        let env = EnvironmentVariables::from_data(
            [("PATH".into(), self.root().to_str().unwrap().into())].into(),
        );
        prepare_remote(
            &self.root().join("sessions"),
            "box",
            RemoteTarget::Attach(NAME.into()),
            Some(Path::new(env!("CARGO_BIN_EXE_yinz"))),
            &env,
            Instant::now() + default_timeout(),
            cancelled,
        )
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

    fn calls(&self) -> Vec<String> {
        let calls = fs::read_to_string(self.root().join("calls")).unwrap_or_default();
        calls.lines().map(str::to_owned).collect()
    }

    /// What each `ssh` was for.
    fn kinds(&self) -> Vec<&'static str> {
        let kind = |call: &String| match call {
            call if call.contains(" -G ") => "configuration",
            call if call.contains(" -L ") => "forward",
            call if call.contains("'remote-relay'") => "relay",
            call if call.contains("'remote-session'") => "bootstrap",
            _ => "other",
        };
        self.calls().iter().map(kind).collect()
    }

    /// This attempt's one-time fingerprint, which no other process has.
    fn fingerprint(&self) -> String {
        let calls = self.calls();
        let relay = calls
            .iter()
            .find(|call| call.contains("'remote-relay'"))
            .expect("no relay was started");
        let (_, rest) = relay.split_once("'--client-fingerprint' '").unwrap();
        rest.split_once('\'').unwrap().0.to_owned()
    }

    /// The local ends, which have a socket of this host in their arguments.
    fn helpers(&self) -> Vec<Pid> {
        let sockets = self.root().join("client");
        processes(|arg| Path::new(arg).starts_with(&sockets))
    }

    fn assert_no_local_end(&self) {
        assert_eq!(self.helpers(), []);
        let sockets: Vec<_> = fs::read_dir(self.root().join("client"))
            .map(|entries| entries.map(|entry| entry.unwrap().path()).collect())
            .unwrap_or_default();
        assert_eq!(sockets, Vec::<PathBuf>::new());
    }

    /// The relay is told that it is not needed, rather than left to its own limit.
    fn assert_relay_released(&self, started: Instant) {
        let fingerprint = self.fingerprint();
        wait_for("the relay to exit", || relays(&fingerprint).is_empty());
        let took = started.elapsed();
        assert!(took < RELEASED_BY_THE_CLIENT, "{took:?}");
    }

    fn assert_session_remains(&self) {
        assert!(self.session.list_panes().is_some(), "the session is gone");
    }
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
    // The answer of 0.1.0-alpha.45.
    host.relay(
        r#"relay() {
  cat >&2 <<'END'
error: unrecognized subcommand 'remote-relay'

Usage: yinz [OPTIONS] [COMMAND]

For more information, try '--help'.
END
  return 2
}"#,
    );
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
    read -r line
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
  sh -c "$command" | { read -r line; : > "$dir/held"; cat; }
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

/// The window, the helper, the relay and the session are the real ones. Takes over 3 s, because the
/// helper reports lost contact only after 3 s of silence.
#[test]
fn a_window_delivers_input_typed_during_a_cut_once_and_in_order() {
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
    host.relay(&format!(
        r#"relay() {{
  sh -c "$command" | {{
    read -r line
    echo "$line" | sed 's/.*"port":\([0-9]*\).*/\1/' > "$dir/port.part"
    mv "$dir/port.part" "$dir/port"
    echo "$line" | sed 's/"port":[0-9]*/"port":{}/'
    cat
  }}
}}"#,
        path.port()
    ));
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
    drop(window);
    host.assert_no_local_end();
}
