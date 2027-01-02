//! What a broker finds of the one before it, with supervisors that are real processes.

use super::*;

use std::os::unix::net::{UnixListener, UnixStream};

use yinz_types::input::command::RunCommand;

use crate::pty_host::client::{pty_host_client_tests, PtyHostHandle, SpawnParams};
use crate::pty_host::protocol::WireWinsize;
use crate::pty_host::remote::broker::{serve, PANE_TOKEN_ENV};
use crate::pty_host::remote::protocol::{
    read_frame, write_control, write_input, BrokerToServerMsg, Frame, RemotePaneEntry,
    ResumeRefusal, ServerToBrokerMsg, REMOTE_PROTOCOL_VERSION,
};

use crate::pty_host::remote::session::ORPHAN_TIMEOUT_ENV;

#[path = "broker_fixture.rs"]
mod broker_fixture;

const TOKEN: &str = "0123456789ab";

/// A machine with a socket directory of its own. Ends every pane there when it is dropped, because
/// supervisors outlive whoever started them.
pub(in crate::pty_host) struct Machine {
    root: broker_fixture::Fixture,
    pub(in crate::pty_host) host_bin: PathBuf,
}

/// Whose pane a supervisor is started for.
#[derive(Clone, Copy)]
pub(in crate::pty_host) enum StartedBy {
    /// This version's broker.
    Broker(&'static str),
    /// A broker that only told the process in the pane. Only Linux can read it there.
    #[cfg(target_os = "linux")]
    OldBroker(&'static str),
    Session,
}

impl Machine {
    pub(in crate::pty_host) fn new() -> Self {
        let root = broker_fixture::Fixture::new();
        let host_bin =
            pty_host_client_tests::write_host_wrapper_with_socket_dir(root.path(), root.path());
        Self { root, host_bin }
    }

    fn sockets(&self) -> PathBuf {
        self.root
            .path()
            .join(&*yinz_runtime::consts::CLIENT_SERVER_CONTRACT_DIR)
    }

    /// Start a pane, and return what keeps it attached together with its supervisor's socket.
    pub(in crate::pty_host) fn start(
        &self,
        by: StartedBy,
        script: &str,
    ) -> (PtyHostHandle, PathBuf) {
        let deadline = Instant::now() + yinz_test_support::default_timeout();
        let (broker_pane, env, session_name) = match by {
            StartedBy::Broker(token) => (Some(token.to_owned()), vec![], None),
            #[cfg(target_os = "linux")]
            StartedBy::OldBroker(token) => (
                None,
                vec![(PANE_TOKEN_ENV.to_owned(), token.to_owned())],
                None,
            ),
            StartedBy::Session => (None, vec![], Some("local".into())),
        };
        let pending = loop {
            let started = client::spawn(SpawnParams {
                broker_pane: broker_pane.clone(),
                job_control: false,
                host_bin: &self.host_bin,
                terminal_id: TerminalId::new(1),
                session_name: session_name.clone(),
                cmd: RunCommand {
                    command: "/bin/sh".into(),
                    args: vec!["-c".to_owned(), script.to_owned()],
                    ..RunCommand::default()
                },
                termios: None,
                initial_size: Some(WireWinsize {
                    cols: 80,
                    rows: 24,
                    width_in_pixels: 0,
                    height_in_pixels: 0,
                }),
                arg0: None,
                env: env.clone(),
                login_session: false,
            });
            match started {
                Ok(pending) => break pending,
                // A test beside this one has forked while the wrapper was still being written.
                Err(e)
                    if format!("{e:#}").contains("Text file busy") && Instant::now() < deadline =>
                {
                    std::thread::sleep(Duration::from_millis(20));
                },
                Err(e) => panic!("{e:#}"),
            }
        };
        let handle = pending.finish(Box::new(|_, _, _| {}), None).handle;
        let socket = handle.control_socket.clone().expect("no control socket");
        (handle, socket)
    }

    /// Start a pane whose broker is gone, and which has printed `ready` since.
    pub(in crate::pty_host) fn abandoned(&self, by: StartedBy, script: &str) -> PathBuf {
        let (handle, socket) = self.start(by, script);
        handle.release();
        wait_for(|| {
            let status = client::query(&socket).unwrap();
            !status.attached && status.buffered_bytes >= "ready".len()
        });
        socket
    }

    pub(in crate::pty_host) fn recovery(&self) -> Recovery {
        Recovery::new(self.sockets())
    }

    pub(in crate::pty_host) fn listen(&self, name: &str) -> (UnixListener, PathBuf) {
        let socket = self.root.path().join(name);
        (UnixListener::bind(&socket).unwrap(), socket)
    }

    /// Run a broker, and return where it listens.
    pub(in crate::pty_host) fn broker(&self) -> PathBuf {
        let (listener, socket) = self.listen("broker");
        let (host_bin, recovery) = (self.host_bin.clone(), self.recovery());
        std::thread::spawn(move || serve(listener, host_bin, Some(recovery), None));
        socket
    }
}

fn wait_for(mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + yinz_test_support::default_timeout();
    while !condition() {
        assert!(Instant::now() < deadline, "timed out");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// A session's connection to a broker.
pub(in crate::pty_host) struct Peer {
    socket: UnixStream,
    /// The output that has arrived, and how much of the pane's output this session has seen or
    /// been told that it lost.
    output: String,
    received: u64,
}

impl Peer {
    pub(in crate::pty_host) fn connect(broker: &Path) -> Self {
        let mut socket = UnixStream::connect(broker).unwrap();
        socket
            .set_read_timeout(Some(yinz_test_support::default_timeout()))
            .unwrap();
        let hello = ServerToBrokerMsg::Hello {
            protocol_version: REMOTE_PROTOCOL_VERSION,
            yinz_version: "0.0.0-test".to_owned(),
            windows_input: false,
            questions: false,
            permissions: false,
        };
        write_control(&mut socket, &hello).unwrap();
        let mut peer = Self {
            socket,
            output: String::new(),
            received: 0,
        };
        assert!(matches!(peer.message(), BrokerToServerMsg::HelloAck { .. }));
        peer
    }

    fn message(&mut self) -> BrokerToServerMsg {
        loop {
            match read_frame(&mut self.socket).unwrap().expect("hung up") {
                Frame::Output(bytes) => {
                    self.received += bytes.len() as u64;
                    self.output.push_str(&String::from_utf8_lossy(&bytes));
                },
                frame => return frame.decode_control().unwrap(),
            }
        }
    }

    pub(in crate::pty_host) fn resume(&mut self, token: &str, received: u64) -> BrokerToServerMsg {
        let request = ServerToBrokerMsg::Resume {
            pane_token: token.to_owned(),
            received,
            owner: None,
        };
        write_control(&mut self.socket, &request).unwrap();
        let answer = self.message();
        if let BrokerToServerMsg::Resumed { dropped, .. } = answer {
            self.received = received + dropped;
        }
        answer
    }

    pub(in crate::pty_host) fn type_line(&mut self, line: &str) {
        write_input(&mut self.socket, format!("{line}\n").as_bytes()).unwrap();
    }

    pub(in crate::pty_host) fn read_until(&mut self, wanted: &str) {
        while !self.output.contains(wanted) {
            if let Frame::Output(bytes) = read_frame(&mut self.socket).unwrap().expect("hung up") {
                self.received += bytes.len() as u64;
                self.output.push_str(&String::from_utf8_lossy(&bytes));
            }
        }
    }
}

fn panes(broker: &Path) -> Vec<RemotePaneEntry> {
    let (entries, incomplete) = listing(broker);
    assert!(!incomplete);
    entries
}

fn listing(broker: &Path) -> (Vec<RemotePaneEntry>, bool) {
    let mut peer = Peer::connect(broker);
    write_control(&mut peer.socket, &ServerToBrokerMsg::ListPanes).unwrap();
    match peer.message() {
        BrokerToServerMsg::PaneList {
            entries,
            incomplete,
        } => (entries, incomplete),
        other => panic!("{other:?}"),
    }
}

fn refusal(answer: &BrokerToServerMsg) -> ResumeRefusal {
    match answer {
        BrokerToServerMsg::ResumeRefused { kind, .. } => *kind,
        other => panic!("expected a refusal, got {other:?}"),
    }
}

/// Repeats what it is told, and says who it is.
pub(in crate::pty_host) const ECHO: &str =
    "stty -echo; echo ready pid=$$; while read -r line; do echo \"got:$line\"; done";

#[test]
fn a_broker_picks_up_the_panes_of_the_one_before_it() {
    let machine = Machine::new();
    let socket = machine.abandoned(StartedBy::Broker(TOKEN), ECHO);
    let child = client::query(&socket).unwrap().child_pid.unwrap();
    let broker = machine.broker();

    let listed = panes(&broker);
    assert_eq!(listed.len(), 1, "{listed:?}");
    assert_eq!(listed[0].pane_token, TOKEN);
    assert!(!listed[0].attached);
    assert!(listed[0].command.starts_with("/bin/sh"), "{listed:?}");

    // Long enough for the first read of a pane that prints nothing to come back empty.
    std::thread::sleep(Duration::from_millis(200));
    let mut peer = Peer::connect(&broker);
    // How much the pane had printed under the old broker is known to the session only.
    let answer = peer.resume(TOKEN, 1000);
    assert!(
        matches!(answer, BrokerToServerMsg::Resumed { dropped, at_least: true } if dropped > 0),
        "{answer:?}"
    );
    peer.read_until(&format!("ready pid={child}"));
    peer.type_line("hello");
    peer.read_until("got:hello");
    let status = client::query(&socket).unwrap();
    assert!(status.attached);
    assert_eq!(status.broker_pane.as_deref(), Some(TOKEN));

    // From here on both sides count alike, so a reconnect continues where the session was.
    let received = peer.received;
    peer.type_line("missed");
    peer.socket.shutdown(std::net::Shutdown::Both).unwrap();
    wait_for(|| !panes(&broker)[0].attached);
    let mut peer = Peer::connect(&broker);
    assert_eq!(
        peer.resume(TOKEN, received),
        BrokerToServerMsg::Resumed {
            dropped: 0,
            at_least: false
        }
    );
    peer.read_until("got:missed\r\n");
    assert_eq!(peer.output, "got:missed\r\n");
    write_control(&mut peer.socket, &ServerToBrokerMsg::Terminate).unwrap();
    wait_for(|| client::socket_is_dead(&socket));
}

#[test]
fn a_theme_resolved_during_replay_reaches_the_connection_that_finishes_it() {
    use crate::pty_host::remote::session::ResumeStep;
    use protocol::{read_msg, write_msg, HostToServerMsg, ServerToHostMsg};
    use yinz_types::agent::theme::*;

    for supersede in [false, true] {
        let machine = Machine::new();
        let socket = machine.abandoned(StartedBy::Broker(TOKEN), ECHO);
        let registry = Arc::new(PaneRegistry::new());
        machine.recovery().pick_up_panes(&registry);
        let pane = registry.get(TOKEN).unwrap();
        let claim = || {
            let (socket, peer) = UnixStream::pair().unwrap();
            peer.set_read_timeout(Some(yinz_test_support::default_timeout()))
                .unwrap();
            let wire = Arc::new(std::sync::Mutex::new(socket));
            let generation = pane.try_begin_attach(&wire, Some("owner".into())).unwrap();
            (wire, generation, peer)
        };
        let first = claim();
        let report = |msg| {
            let mut stream = UnixStream::connect(&socket).unwrap();
            write_msg(&mut stream, &msg).unwrap();
            assert!(matches!(
                read_msg(&mut stream).unwrap(),
                Some(HostToServerMsg::Status(_))
            ));
        };
        let mut event = AgentThemeEvent {
            version: EVENT_VERSION,
            launch_id: "managed".into(),
            snapshot: Some(AgentThemeSnapshot::pending("codex")),
        };
        report(ServerToHostMsg::AgentTheme(event.clone()));
        pane.retain_agent_theme(event.clone()).unwrap();
        event.snapshot.as_mut().unwrap().availability = Availability::Available;
        report(ServerToHostMsg::ResolveAgentTheme(event.clone()));
        let replies = pane.theme_replies();
        let queued = || replies.lock().unwrap().get("managed").is_some();
        wait_for(queued);
        // Let a full status poll run while replay still owns the wire.
        pane.request_git_probe(machine.root.path().display().to_string(), None);
        wait_for(|| pane.git_probe().is_some());
        assert!(queued());
        let (wire, generation, mut peer) = if supersede { claim() } else { first };
        let (bytes, dropped, _) = pane.begin_replay(0);
        assert!(matches!(
            pane.resume_step(dropped + bytes.len() as u64, &wire, generation),
            ResumeStep::Attached
        ));
        loop {
            let msg: BrokerToServerMsg = read_frame(&mut peer)
                .unwrap()
                .unwrap()
                .decode_control()
                .unwrap();
            if let BrokerToServerMsg::StatusReport {
                resolved_theme: Some(reply),
                ..
            } = msg
            {
                assert_eq!(reply.launch_id, event.launch_id);
                assert_eq!(Some(reply.snapshot), event.snapshot);
                break;
            }
        }
        wait_for(|| !queued());
        pane.terminate();
    }
}

fn spawn_reply(machine: &Machine, script: &str) -> BrokerToServerMsg {
    let mut peer = Peer::connect(&machine.broker());
    let spawn = ServerToBrokerMsg::Spawn {
        cmd: RunCommand {
            command: "/bin/sh".into(),
            args: vec!["-c".to_owned(), script.to_owned()],
            ..RunCommand::default()
        },
        initial_size: None,
        env: vec![],
        terminal_id: 1,
        owner: None,
    };
    write_control(&mut peer.socket, &spawn).unwrap();
    peer.message()
}

#[test]
fn a_broker_reports_a_supervisor_socket_path_that_does_not_fit() {
    let mut machine = Machine::new();
    let root = machine.root.path();
    let sockets = root.join("s".repeat(yinz_runtime::consts::YINZ_SOCK_MAX_LENGTH));
    let wrapper = root.join("wrapper");
    std::fs::create_dir(&wrapper).unwrap();
    machine.host_bin =
        pty_host_client_tests::write_host_wrapper_with_socket_dir(&wrapper, &sockets);
    let reply = spawn_reply(&machine, "exit 0");
    let BrokerToServerMsg::SpawnFailed { message, .. } = reply else {
        panic!("{reply:?}")
    };
    assert!(
        message.contains("control socket") && message.contains("byte limit"),
        "{message}"
    );
}

#[test]
fn a_pane_that_a_broker_starts_names_the_token_it_goes_by() {
    let machine = Machine::new();
    let BrokerToServerMsg::Spawned { pane_token } = spawn_reply(&machine, ECHO) else {
        panic!("the pane did not start");
    };
    let sockets = supervisor_sockets(&protocol::socket_dir(&machine.sockets())).unwrap();
    assert_eq!(sockets.len(), 1);
    let status = client::query(&sockets[0]).unwrap();
    assert_eq!(status.broker_pane, Some(pane_token));
    assert_eq!(status.session_name, None);
}

/// The supervisors of v0.1.2 and v0.1.3 go on running through an upgrade.
#[cfg(target_os = "linux")]
#[test]
fn a_pane_of_an_older_broker_is_known_by_its_process() {
    let machine = Machine::new();
    let (held, socket) = machine.start(StartedBy::OldBroker(TOKEN), ECHO);
    let registry = Arc::new(PaneRegistry::new());
    let recovery = machine.recovery();
    wait_for(|| {
        matches!(
            broker_pane(&client::query(&socket).unwrap()),
            BrokerPane::Token(_)
        )
    });
    assert_eq!(recovery.look_for(&registry, TOKEN), Missing::Unclear);
    held.release();
    wait_for(|| !client::query(&socket).unwrap().attached);
    let status = client::query(&socket).unwrap();
    assert!(take_over(&socket, &status, "ba9876543210", &registry).is_err());
    recovery.pick_up_panes(&registry);
    assert!(registry.get(TOKEN).is_some());
    let status = client::query(&socket).unwrap();
    assert_eq!(status.broker_pane.as_deref(), Some(TOKEN));
}

#[cfg(target_os = "linux")]
mod released {
    use super::*;
    use crate::pty_host::fdpass::send_fd;
    use protocol::{read_msg, write_msg, HostToServerMsg, ServerToHostMsg, PROTOCOL_VERSION};

    // v0.1.2 and v0.1.3 ignore broker_pane. They report the displaced session in the
    // acknowledgement and can still drain a queued Master event after sending the descriptor.
    fn recover(
        adopt_before: Option<usize>,
        late_drains: usize,
    ) -> (Result<()>, Arc<PaneRegistry>, HostStatus) {
        let machine = Machine::new();
        let original = machine.abandoned(StartedBy::OldBroker(TOKEN), ECHO);
        let snapshot = client::query(&original).unwrap();
        let (listener, socket) = machine.listen("released");
        let mut status = snapshot.clone();
        let peer = std::thread::spawn(move || {
            let pty = nix::pty::openpty(None, None).unwrap();
            let mut buffered = b"before ".to_vec();
            let mut control: Option<UnixStream> = None;
            let mut transfers = 0;
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                if let Some(mut old) = control.take() {
                    old.set_nonblocking(true).unwrap();
                    match read_msg::<ServerToHostMsg, _>(&mut old) {
                        Ok(None | Some(ServerToHostMsg::Release)) => status.attached = false,
                        Err(e)
                            if e.downcast_ref::<std::io::Error>()
                                .is_some_and(|e| e.kind() == std::io::ErrorKind::WouldBlock) =>
                        {
                            control = Some(old)
                        },
                        other => panic!("{other:?}"),
                    }
                }
                let Some(request) = read_msg(&mut stream).unwrap() else {
                    break;
                };
                if matches!(request, ServerToHostMsg::Query) {
                    status.buffered_bytes = buffered.len();
                    write_msg(&mut stream, &HostToServerMsg::Status(status.clone())).unwrap();
                    continue;
                }
                let ServerToHostMsg::Attach { session_name, .. } = request else {
                    panic!("{request:?}");
                };
                assert!(!status.attached);
                transfers += 1;
                if adopt_before == Some(transfers) {
                    // A local server adopted and released since the last query.
                    status.session_name = Some("rescued".into());
                }
                if let Some(old) = status.session_name.take() {
                    status.previous_sessions.as_mut().unwrap().push(old);
                }
                status.session_name = session_name;
                status.attached = true;
                status.buffered_bytes = 0;
                let reply = HostToServerMsg::AttachAck {
                    protocol_version: PROTOCOL_VERSION,
                    yinz_version: "0.1.3".into(),
                    host_id: status.host_id.clone(),
                    host_pid: status.host_pid,
                    child_pid: status.child_pid.unwrap(),
                    cmd: RunCommand::default(),
                    status: status.clone(),
                    buffered_base64: protocol::encode_buffered(&buffered),
                    dropped_bytes: if transfers == 1 { 3 } else { 0 },
                    owners: None,
                    orphaned_for: None,
                };
                write_msg(&mut stream, &reply).unwrap();
                send_fd(&stream, &pty.master).unwrap();
                control = Some(stream);
                // Only the next Attach can return what this poll drained into the ring.
                buffered.clear();
                if transfers <= late_drains {
                    buffered.extend_from_slice(format!("prompt{transfers} ").as_bytes());
                } else {
                    nix::unistd::write(&pty.slave, b"live").unwrap();
                }
            }
            status
        });
        let registry = Arc::new(PaneRegistry::new());
        let result = take_over(&socket, &snapshot, TOKEN, &registry);
        drop(UnixStream::connect(&socket).unwrap());
        (result, registry, peer.join().unwrap())
    }

    #[test]
    fn local_adoption_stops_legacy_recovery_at_each_transfer() {
        for transfer in [1, 2] {
            let (result, registry, status) = recover(Some(transfer), 1);
            assert!(result.is_err());
            assert!(registry.get(TOKEN).is_none());
            assert!(!status.attached);
            assert!(matches!(broker_pane(&status), BrokerPane::NotOne));
        }
    }

    #[test]
    fn late_legacy_drain_precedes_live_output() {
        let (result, registry, _) = recover(None, 2);
        result.unwrap();
        let pane = registry.get(TOKEN).unwrap();
        assert!(pane.wait_for_output_drained(yinz_test_support::default_timeout()));
        assert_eq!(
            pane.begin_replay(10),
            (b"before prompt1 prompt2 live".to_vec(), 4, true)
        );
    }

    #[test]
    fn a_continually_refilled_ring_leaves_legacy_recovery_retryable() {
        let (result, registry, status) = recover(None, usize::MAX);
        assert!(result.unwrap_err().to_string().contains("kept buffering"));
        assert!(registry.get(TOKEN).is_none());
        assert!(!status.attached);
        assert_eq!(status.buffered_bytes, b"prompt4 ".len());
    }
}

#[test]
fn a_token_is_taken_from_an_environment_only_if_a_broker_can_have_made_it() {
    let environ = |value: &str| format!("HOME=/home\0{PANE_TOKEN_ENV}={value}\0PATH=/bin\0");
    let token = |value: &str| token_in_environ(environ(value).as_bytes());
    assert_eq!(token(TOKEN).as_deref(), Some(TOKEN));
    for other in [
        "",
        "0123456789a",
        "0123456789abc",
        "0123456789ag",
        "../../etc/pw",
    ] {
        assert_eq!(token(other), None, "{other}");
    }
    assert_eq!(token_in_environ(b"HOME=/home\0"), None);
}

#[test]
fn the_panes_of_a_local_session_are_left_alone() {
    let machine = Machine::new();
    let socket = machine.abandoned(StartedBy::Session, ECHO);
    let broker = machine.broker();
    assert!(panes(&broker).is_empty());
    let answer = Peer::connect(&broker).resume(TOKEN, 0);
    assert_eq!(refusal(&answer), ResumeRefusal::Unknown);
    assert!(!client::query(&socket).unwrap().attached);
}

/// `Unknown` ends a pane in the session that asks, so it must not be a guess.
#[test]
fn a_pane_is_not_given_up_while_a_supervisor_does_not_answer() {
    let machine = Machine::new();
    let dir = protocol::socket_dir(&machine.sockets());
    std::fs::create_dir_all(&dir).unwrap();
    let silent = UnixListener::bind(dir.join("silent.sock")).unwrap();
    let broker = machine.broker();
    let asked = Instant::now();
    let answer = Peer::connect(&broker).resume(TOKEN, 0);
    assert_eq!(refusal(&answer), ResumeRefusal::AlreadyAttached);
    let BrokerToServerMsg::ResumeRefused { reason, .. } = answer else {
        unreachable!()
    };
    assert!(
        reason.contains("yinz pty-host list") && reason.contains("yinz pty-host adopt ID"),
        "{reason}"
    );
    // A session waits five seconds. Before this, the broker has searched once for itself.
    assert!(asked.elapsed() < Duration::from_secs(5));

    drop(silent);
    let answer = Peer::connect(&broker).resume(TOKEN, 0);
    assert_eq!(refusal(&answer), ResumeRefusal::Unknown);
}

/// A supervisor notices the end of its broker a moment after a successor can have looked.
#[test]
fn a_pane_that_the_dying_broker_still_holds_is_found_when_it_is_asked_for() {
    let machine = Machine::new();
    let (held, _) = machine.start(StartedBy::Broker(TOKEN), ECHO);
    let broker = machine.broker();
    assert_eq!(listing(&broker), (vec![], true));
    let answer = Peer::connect(&broker).resume(TOKEN, 0);
    assert_eq!(refusal(&answer), ResumeRefusal::AlreadyAttached);
    let answer = Peer::connect(&broker).resume("ba9876543210", 0);
    assert_eq!(
        refusal(&answer),
        ResumeRefusal::Unknown,
        "the supervisor that is held has said that it is not this pane's"
    );

    held.release();
    let listed = panes(&broker);
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].pane_token, TOKEN);
    assert!(!listed[0].attached);
    let mut peer = Peer::connect(&broker);
    let answer = peer.resume(TOKEN, 0);
    assert!(
        matches!(answer, BrokerToServerMsg::Resumed { .. }),
        "{answer:?}"
    );
    peer.type_line("hello");
    peer.read_until("got:hello");
}

#[test]
fn two_brokers_never_pick_up_the_same_pane() {
    let machine = Machine::new();
    machine.abandoned(StartedBy::Broker(TOKEN), ECHO);
    let found: Vec<_> = std::thread::scope(|scope| {
        let searches: Vec<_> = (0..4)
            .map(|_| {
                scope.spawn(|| {
                    let registry = Arc::new(PaneRegistry::new());
                    machine.recovery().pick_up_panes(&registry);
                    registry
                })
            })
            .collect();
        searches
            .into_iter()
            .map(|search| search.join().unwrap())
            .collect()
    });
    assert_eq!(
        found.iter().map(|registry| registry.len()).sum::<usize>(),
        1
    );
}

/// A machine that is busy enough to answer late must not lose the pane for it.
#[test]
fn a_pane_that_is_found_after_the_search_gave_up_is_still_there() {
    let machine = Machine::new();
    machine.abandoned(StartedBy::Broker(TOKEN), ECHO);
    let recovery = Recovery {
        timeout: Duration::from_millis(1),
        ..machine.recovery()
    };
    let registry = Arc::new(PaneRegistry::new());
    wait_for(|| {
        if registry.get(TOKEN).is_none() {
            assert!(
                recovery.look_for(&registry, TOKEN) == Missing::Unclear
                    || registry.get(TOKEN).is_some()
            );
        }
        registry.get(TOKEN).is_some()
    });
}

#[test]
fn killing_a_recovery_test_ends_its_detached_local_pane() {
    broker_fixture::assert_cleanup(|| {
        let machine = Machine::new();
        let socket = machine.abandoned(StartedBy::Session, ECHO);
        (machine, socket)
    });
}
