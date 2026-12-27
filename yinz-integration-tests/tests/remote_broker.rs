//! What becomes of the panes on a remote machine when its broker dies, with the shipped binary.

#![cfg(unix)]

use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
#[path = "../../yinz-process/src/unit/broker_fixture.rs"]
mod broker_fixture;
use std::time::{Duration, Instant};

use nix::sys::signal::kill;
use nix::unistd::Pid;
use yinz_server::pty_host::client;
use yinz_server::pty_host::remote::broker::broker_socket_path;
use yinz_server::pty_host::remote::protocol::{
    read_frame, write_control, write_input, BrokerToServerMsg, Frame, RemotePaneEntry,
    ResumeRefusal, ServerToBrokerMsg, REMOTE_PROTOCOL_VERSION,
};
use yinz_server::pty_host::remote::session::ORPHAN_TIMEOUT_ENV;
use yinz_types::input::command::RunCommand;

/// Says who it is, and repeats what it is told.
const ECHO: &str = "stty -echo; echo pid=$$.; while read -r line; do echo \"got:$line.\"; done";

/// A remote machine. Everything on it ends with the test.
struct Machine {
    root: broker_fixture::Fixture,
    orphan_timeout: &'static str,
}

impl Machine {
    fn new(orphan_timeout: &'static str) -> Self {
        let mut machine = Self {
            root: broker_fixture::Fixture::new(),
            orphan_timeout,
        };
        machine.start_broker();
        machine
    }

    fn sockets(&self) -> PathBuf {
        self.root
            .path()
            .join(&*yinz_runtime::consts::CLIENT_SERVER_CONTRACT_DIR)
    }

    fn start_broker(&mut self) {
        self.root.request(self.orphan_timeout);
        wait_for("the broker", || {
            UnixStream::connect(self.broker_socket()).is_ok()
        });
    }

    fn broker_socket(&self) -> PathBuf {
        broker_socket_path(&self.sockets())
    }

    /// End the broker with no chance to say goodbye.
    fn kill_broker(&mut self) {
        self.root.request("stop");
    }

    fn list(&self) -> Vec<RemotePaneEntry> {
        let mut peer = Pane::connect(&self.broker_socket());
        write_control(&mut peer.socket, &ServerToBrokerMsg::ListPanes).unwrap();
        let BrokerToServerMsg::PaneList {
            entries,
            incomplete: false,
        } = peer.message()
        else {
            panic!("expected a complete list");
        };
        entries
    }

    fn supervisors(&self) -> Vec<PathBuf> {
        std::fs::read_dir(self.sockets().join("pty"))
            .into_iter()
            .flatten()
            .map(|entry| entry.unwrap().path())
            .filter(|path| {
                path.extension()
                    .is_some_and(|extension| extension == "sock")
            })
            .collect()
    }
}

fn wait_for(what: &str, mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + yinz_test_support::default_timeout();
    while !condition() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn is_alive(pid: i32) -> bool {
    kill(Pid::from_raw(pid), None).is_ok()
}

/// A session's connection to a pane.
struct Pane {
    socket: UnixStream,
    token: String,
    output: String,
    /// The output that the session has, or knows to be lost.
    received: u64,
}

impl Pane {
    fn connect(broker: &Path) -> Self {
        let mut socket = UnixStream::connect(broker).unwrap();
        socket
            .set_read_timeout(Some(yinz_test_support::default_timeout()))
            .unwrap();
        let hello = ServerToBrokerMsg::Hello {
            protocol_version: REMOTE_PROTOCOL_VERSION,
            yinz_version: "0.0.0-test".to_owned(),
            windows_input: true,
        };
        write_control(&mut socket, &hello).unwrap();
        let mut pane = Self {
            socket,
            token: String::new(),
            output: String::new(),
            received: 0,
        };
        assert!(matches!(
            pane.message(),
            BrokerToServerMsg::HelloAck {
                windows_input: true,
                ..
            }
        ));
        pane
    }

    fn open(machine: &Machine, script: &str) -> Self {
        let mut pane = Self::connect(&machine.broker_socket());
        let spawn = ServerToBrokerMsg::Spawn {
            cmd: RunCommand {
                command: "/bin/sh".into(),
                args: vec!["-c".to_owned(), script.to_owned()],
                ..RunCommand::default()
            },
            initial_size: None,
            env: vec![],
            terminal_id: 1,
            owner: Some("test".to_owned()),
        };
        write_control(&mut pane.socket, &spawn).unwrap();
        match pane.message() {
            BrokerToServerMsg::Spawned { pane_token } => pane.token = pane_token,
            other => panic!("{other:?}"),
        }
        pane
    }

    /// Come back to the pane as the client does. Returns how much output is lost.
    fn resume(&self, machine: &Machine) -> (Self, u64) {
        self.resume_as(machine, "test").unwrap()
    }

    fn resume_as(&self, machine: &Machine, owner: &str) -> Result<(Self, u64), ResumeRefusal> {
        let mut pane = Self::connect(&machine.broker_socket());
        pane.token.clone_from(&self.token);
        let resume = ServerToBrokerMsg::Resume {
            pane_token: self.token.clone(),
            received: self.received,
            owner: Some(owner.to_owned()),
        };
        write_control(&mut pane.socket, &resume).unwrap();
        match pane.message() {
            BrokerToServerMsg::Resumed { dropped, .. } => {
                pane.received = self.received + dropped;
                Ok((pane, dropped))
            },
            BrokerToServerMsg::ResumeRefused { kind, .. } => Err(kind),
            other => panic!("{other:?}"),
        }
    }

    fn frame(&mut self) -> Option<Frame> {
        let frame = read_frame(&mut self.socket).unwrap()?;
        if let Frame::Output(bytes) = &frame {
            self.received += bytes.len() as u64;
            self.output.push_str(&String::from_utf8_lossy(bytes));
        }
        Some(frame)
    }

    fn message(&mut self) -> BrokerToServerMsg {
        loop {
            let frame = self.frame().expect("the broker hung up");
            if !matches!(frame, Frame::Output(_)) {
                return frame.decode_control().unwrap();
            }
        }
    }

    fn read_until(&mut self, wanted: &str) {
        while !self.output.contains(wanted) {
            assert!(self.frame().is_some(), "hung up at {:?}", self.output);
        }
    }

    fn type_line(&mut self, line: &str) {
        write_input(&mut self.socket, format!("{line}\n").as_bytes()).unwrap();
    }

    /// The process that says so in this pane.
    fn pid(&mut self) -> i32 {
        self.read_until(".");
        let (_, pid) = self.output.split_once("pid=").unwrap();
        pid.split_once('.').unwrap().0.parse().unwrap()
    }
}

#[test]
fn panes_go_on_under_a_new_broker_after_theirs_is_killed() {
    let mut machine = Machine::new("600");
    let mut panes: Vec<_> = (0..3).map(|_| Pane::open(&machine, ECHO)).collect();
    let pids: Vec<_> = panes.iter_mut().map(Pane::pid).collect();
    panes[0].type_line("before");
    panes[0].read_until("got:before.");

    machine.kill_broker();
    assert!(pids.iter().all(|pid| is_alive(*pid)));
    machine.start_broker();

    for (number, (pane, pid)) in panes.iter().zip(&pids).enumerate() {
        let (mut back, dropped) = pane.resume(&machine);
        assert!(dropped > 0, "a loss that cannot be ruled out is not told");
        back.type_line(&format!("after {number}"));
        back.read_until(&format!("got:after {number}."));
        assert!(is_alive(*pid), "pane {number} runs another process");
        // The connection can fail again without another loss.
        back.socket.shutdown(std::net::Shutdown::Both).unwrap();
        let (mut again, dropped) = back.resume(&machine);
        assert_eq!(dropped, 0);
        again.type_line("again");
        again.read_until("got:again.");
        write_control(&mut again.socket, &ServerToBrokerMsg::Terminate).unwrap();
        wait_for("the pane to end", || !is_alive(*pid));
    }
}

#[test]
fn broker_recovery_preserves_confirmed_and_tentative_adoptions() {
    for confirmed in [true, false] {
        let mut machine = Machine::new("600");
        let mut original = Pane::open(&machine, ECHO);
        original.pid();
        write_control(&mut original.socket, &ServerToBrokerMsg::Release).unwrap();
        while !matches!(original.message(), BrokerToServerMsg::Released) {}
        let (mut adopter, _) = original.resume_as(&machine, "adopter").unwrap();
        assert!(matches!(adopter.message(), BrokerToServerMsg::Ping));
        if confirmed {
            write_control(&mut adopter.socket, &ServerToBrokerMsg::Pong).unwrap();
            // A second frame proves that the broker has processed the confirmation.
            adopter.type_line("confirmed");
            adopter.read_until("got:confirmed.");
        }
        machine.kill_broker();
        machine.start_broker();
        let mut back = if confirmed {
            assert!(matches!(
                original.resume_as(&machine, "test"),
                Err(ResumeRefusal::AdoptedElsewhere)
            ));
            adopter.resume_as(&machine, "adopter").unwrap().0
        } else {
            let (mut back, _) = original.resume(&machine);
            assert!(matches!(back.message(), BrokerToServerMsg::Ping));
            back
        };
        back.type_line("recovered");
        back.read_until("got:recovered.");
        write_control(&mut back.socket, &ServerToBrokerMsg::Terminate).unwrap();
    }
}

#[test]
fn listing_after_a_crash_keeps_the_original_orphan_clock() {
    let mut machine = Machine::new("8");
    let mut pane = Pane::open(&machine, ECHO);
    let pid = pane.pid();
    let supervisor = machine.supervisors().pop().unwrap();
    machine.kill_broker();
    wait_for("the supervisor to notice the crash", || {
        !client::query(&supervisor).unwrap().attached
    });
    let detached = Instant::now();
    wait_for("half the orphan allowance to pass", || {
        detached.elapsed() >= Duration::from_secs(4)
    });

    for restart in 0..2 {
        if restart > 0 {
            machine.kill_broker();
        }
        machine.start_broker();
        let entries = machine.list();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].pane_token, pane.token);
        assert!(entries[0].unattached_secs.unwrap() >= 4, "{entries:?}");
    }
    // Allow for the two-second reaper interval and two seconds of termination grace.
    wait_for("the child to exit", || !is_alive(pid));
    assert!(detached.elapsed() < Duration::from_secs(14));
    assert!(machine.list().is_empty());
}

#[test]
fn only_a_session_resuming_the_pane_resets_its_age() {
    let mut machine = Machine::new("600");
    let mut pane = Pane::open(&machine, ECHO);
    pane.pid();
    write_control(&mut pane.socket, &ServerToBrokerMsg::Release).unwrap();
    wait_for("the broker to release the pane", || {
        matches!(pane.message(), BrokerToServerMsg::Released)
    });
    // A query follows any pending control messages in the supervisor's event loop.
    assert!(client::query(&machine.supervisors()[0]).unwrap().attached);
    let detached = Instant::now();
    wait_for("a measurable age before the crash", || {
        detached.elapsed() >= Duration::from_secs(2)
    });

    machine.kill_broker();
    machine.start_broker();
    assert!(machine.list()[0].unattached_secs.unwrap() >= 2);
    let (mut resumed, _) = pane.resume(&machine);
    resumed.type_line("back");
    resumed.read_until("got:back.");

    let crash = Instant::now();
    machine.kill_broker();
    machine.start_broker();
    let age = machine.list()[0].unattached_secs.unwrap();
    assert!(
        age <= crash.elapsed().as_secs(),
        "still unattended for {age}s"
    );
}

/// No other broker may ever be started on the machine.
#[test]
fn panes_end_by_themselves_if_no_broker_comes_back() {
    let mut machine = Machine::new("1");
    let mut pane = Pane::open(&machine, ECHO);
    let pid = pane.pid();
    std::thread::sleep(Duration::from_secs(2));
    assert!(is_alive(pid), "a pane in use has ended");
    machine.kill_broker();
    wait_for("the pane to end", || !is_alive(pid));
}

#[test]
fn a_pane_that_does_not_read_can_be_resized_and_closed() {
    let machine = Machine::new("600");
    let script = "stty raw -echo; trap 'stty size; echo .' WINCH; echo pid=$$.; \
                  while :; do sleep 0.1; done";
    let mut pane = Pane::open(&machine, script);
    let pid = pane.pid();
    // More than a terminal holds, and less than the window.
    write_input(&mut pane.socket, &[b'x'; 60_000]).unwrap();
    write_input(&mut pane.socket, &[b'x'; 60_000]).unwrap();
    let size = yinz_server::pty_host::protocol::WireWinsize {
        cols: 123,
        rows: 45,
        width_in_pixels: 0,
        height_in_pixels: 0,
    };
    write_control(&mut pane.socket, &ServerToBrokerMsg::Resize(size)).unwrap();
    pane.read_until("45 123");
    write_control(&mut pane.socket, &ServerToBrokerMsg::Terminate).unwrap();
    wait_for("the pane to end", || !is_alive(pid));
}

#[test]
fn killing_a_broker_test_ends_its_remote_pane() {
    broker_fixture::assert_cleanup(|| {
        let machine = Machine::new("600");
        let mut pane = Pane::open(&machine, ECHO);
        pane.pid();
        let socket = machine.supervisors().pop().unwrap();
        ((machine, pane), socket)
    });
}
