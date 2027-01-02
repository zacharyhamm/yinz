//! What becomes of the panes on a remote machine when its broker dies, with the shipped binary.

#![forbid(unsafe_code)]
#![cfg(unix)]

use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
#[path = "../../yinz-process/src/unit/broker_fixture.rs"]
mod broker_fixture;
use std::time::{Duration, Instant};

use nix::sys::signal::kill;
use nix::unistd::Pid;
use yinz_server::pty_host::client;
use yinz_server::pty_host::remote::broker::{broker_log_file, broker_socket_path};
use yinz_server::pty_host::remote::protocol::{
    read_frame, write_control, write_input, write_output, BrokerToServerMsg, Frame,
    RemotePaneEntry, ResumeRefusal, ServerToBrokerMsg, REMOTE_PROTOCOL_VERSION,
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

/// What a session can be offered.
#[derive(Clone, Copy, PartialEq)]
enum Knows {
    Nothing,
    Questions,
    Permissions,
}

/// A session's connection to a pane.
struct Pane {
    socket: UnixStream,
    token: String,
    output: String,
    /// The output that the session has, or knows to be lost.
    received: u64,
    knows: Knows,
}

impl Pane {
    fn connect(broker: &Path) -> Self {
        Self::connect_as(broker, Knows::Nothing)
    }

    fn connect_as(broker: &Path, knows: Knows) -> Self {
        let mut socket = UnixStream::connect(broker).unwrap();
        socket
            .set_read_timeout(Some(yinz_test_support::default_timeout()))
            .unwrap();
        let hello = ServerToBrokerMsg::Hello {
            protocol_version: REMOTE_PROTOCOL_VERSION,
            yinz_version: "0.0.0-test".to_owned(),
            windows_input: true,
            questions: knows != Knows::Nothing,
            permissions: knows == Knows::Permissions,
        };
        write_control(&mut socket, &hello).unwrap();
        let mut pane = Self {
            socket,
            token: String::new(),
            output: String::new(),
            received: 0,
            knows,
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
        Self::open_as(machine, script, Knows::Nothing)
    }

    fn open_as(machine: &Machine, script: &str, knows: Knows) -> Self {
        let mut pane = Self::connect_as(&machine.broker_socket(), knows);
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
        let mut pane = Self::connect_as(&machine.broker_socket(), self.knows);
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

fn broker_paths(root: &Path, tmpdir: &Path) -> yinz_runtime::RuntimePaths {
    let mut inputs = yinz_runtime::PathInputs::for_root(root);
    inputs.socket_dir = Some(root.to_owned());
    inputs.temp_dir = tmpdir.to_owned();
    yinz_runtime::RuntimePaths::resolve(&inputs).unwrap()
}

#[test]
fn brokers_with_separate_socket_roots_keep_their_failures_at_rollover() {
    use std::io::{Read, Seek, SeekFrom};

    const LIMIT: u64 = 16 * 1024 * 1024;
    let tmp = tempfile::tempdir_in("/tmp").unwrap();
    let mut a = broker_fixture::Fixture::new();
    let mut b = broker_fixture::Fixture::new();
    let mut blocked = broker_fixture::Fixture::new();
    let prepare = |root: &Path| {
        let paths = broker_paths(root, tmp.path());
        let log = broker_log_file(&paths);
        std::fs::create_dir_all(paths.log_dir()).unwrap();
        std::fs::File::create(&log).unwrap().set_len(LIMIT).unwrap();
        (
            broker_socket_path(paths.socket_dir()),
            log.with_added_extension("old.0"),
        )
    };
    let (first, input_log) = prepare(a.path());
    let (second, output_log) = prepare(b.path());
    let (occupied, failure_log) = prepare(blocked.path());
    std::fs::create_dir_all(occupied.parent().unwrap()).unwrap();
    std::fs::write(&occupied, "occupied").unwrap();

    // A connect-and-drop probe would rotate the log before we send the rejected frame.
    let start = format!("600 {}", tmp.path().display());
    let connect = |socket: &Path| {
        let mut stream = None;
        wait_for("the broker to listen", || {
            stream = UnixStream::connect(socket).ok();
            stream.is_some()
        });
        stream.unwrap()
    };
    a.request(&start);
    b.request(&start);
    let mut first = connect(&first);
    let mut second = connect(&second);
    blocked.request(&start);
    wait_for("the failed start to rotate", || failure_log.exists());
    write_input(&mut first, b"input").unwrap();
    wait_for("the first rejection to rotate", || input_log.exists());
    write_output(&mut second, b"output").unwrap();
    wait_for("the second rejection to rotate", || output_log.exists());

    for (archive, reason) in [
        (failure_log, "not a socket"),
        (input_log, "got Input"),
        (output_log, "got Output"),
    ] {
        let mut file = std::fs::File::open(archive).unwrap();
        file.seek(SeekFrom::Start(LIMIT)).unwrap();
        let mut records = String::new();
        file.read_to_string(&mut records).unwrap();
        assert!(records.contains(reason), "{records}");
    }
}

#[test]
fn the_broker_logs_rejections_without_recording_pane_contents() {
    let machine = Machine::new("600");
    let paths = broker_paths(machine.root.path(), machine.root.path());
    let log = broker_log_file(&paths);
    let spawn = ServerToBrokerMsg::Spawn {
        cmd: RunCommand {
            command: "/missing/private-command".into(),
            args: vec!["private-argument".into()],
            ..Default::default()
        },
        initial_size: None,
        env: vec![("LANG".into(), "private-locale".into())],
        terminal_id: 1,
        owner: None,
    };
    let connect = || UnixStream::connect(machine.broker_socket()).unwrap();
    write_control(&mut connect(), &spawn).unwrap();
    let input = b"private-input";
    write_input(&mut connect(), input).unwrap();
    wait_for("the rejected handshakes", || {
        let records = std::fs::read_to_string(&log).unwrap();
        records.contains("expected a hello, got Spawn")
            && records.contains("expected a control frame, got Input")
    });
    assert!(!paths.log_file().exists());

    let mut peer = Pane::connect(&machine.broker_socket());
    write_control(&mut peer.socket, &spawn).unwrap();
    let BrokerToServerMsg::SpawnFailed { message, .. } = peer.message() else {
        panic!("expected a spawn failure");
    };
    assert!(message.contains("private-command"), "{message}");
    let mut pane = Pane::open(&machine, ECHO);
    write_control(&mut pane.socket, &spawn).unwrap();
    wait_for("the failed spawn and unexpected live request", || {
        let records = std::fs::read_to_string(&log).unwrap();
        records.contains("spawn failed: CommandNotFound")
            && records.contains("unexpected message on a live remote pane: Spawn")
    });
    let records = std::fs::read_to_string(log).unwrap();
    assert!(!records.contains("private-"), "{records}");
    assert!(!records.contains(&format!("{input:?}")), "{records}");
}

#[test]
fn ensure_prints_only_one_json_line() {
    let machine = Machine::new("600");
    let root = machine.root.path();
    let output = std::process::Command::new(std::env::var_os("YINZ_TEST_WORKER_BINARY").unwrap())
        .args(["--pty-broker", "ensure"])
        .env_clear()
        .env("HOME", root)
        .env("TMPDIR", root)
        .env("YINZ_SOCKET_DIR", root)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(
        stdout.ends_with('\n') && stdout.lines().count() == 1,
        "{stdout:?}"
    );
    let endpoint: yinz_server::pty_host::remote::ssh::BrokerEndpoint =
        serde_json::from_str(&stdout).unwrap();
    assert_eq!(Path::new(&endpoint.socket), machine.broker_socket());
    assert_eq!(endpoint.protocol_version, REMOTE_PROTOCOL_VERSION);
    assert_eq!(endpoint.yinz_version, yinz_runtime::consts::VERSION);
}

#[test]
fn a_remote_pane_works_when_neither_process_can_create_logs() {
    let mut machine = Machine {
        root: broker_fixture::Fixture::new(),
        orphan_timeout: "600",
    };
    // A file blocks directory creation even as root or if startup repairs permissions.
    let paths = broker_paths(machine.root.path(), machine.root.path());
    let dir = paths.log_dir();
    std::fs::create_dir_all(dir.parent().unwrap()).unwrap();
    std::fs::write(dir, b"keep").unwrap();
    machine.start_broker();
    let mut pane = Pane::open(&machine, ECHO);
    pane.read_until("pid=");
    pane.type_line("hello");
    pane.read_until("got:hello.");
    assert_eq!(std::fs::read(dir).unwrap(), b"keep");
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
    write_control(
        &mut pane.socket,
        &ServerToBrokerMsg::Resize {
            size,
            temporary: false,
        },
    )
    .unwrap();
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

/// The question commands of hooks in one remote pane. Each line typed into the pane names a file
/// prefix in this directory. With `tool` in front, the hook requests permission for one instead.
struct Hooks(tempfile::TempDir);

const HOOK_GROUP: &str = r#"{"questions":[{"id":"q","question":"Which?","options":[{"label":"Red"},{"label":"Blue"}]}]}"#;

const HOOK_TOOL: &str = r#"{"tool":"Bash","input":{"command":"ls"}}"#;

impl Hooks {
    fn new() -> Self {
        Self(tempfile::tempdir().unwrap())
    }

    fn command(verb: &str) -> String {
        format!(
            "'{}' agent {verb} --kind my-agent --conversation conversation",
            std::env::var("YINZ_TEST_WORKER_BINARY").unwrap()
        )
    }

    /// The pane's process. It outlives its hooks. A pane does not inherit the socket directory,
    /// and the fixture's is not the usual one.
    fn script(&self, machine: &Machine) -> String {
        format!(
            r#"export YINZ_SOCKET_DIR='{sockets}'; stty -echo; cd '{dir}'; echo "$YINZ_REMOTE_PANE_TOKEN" > token; echo ready.
while read -r name; do
  case $name in
    tool*) verb=permission input='{HOOK_TOOL}' ;;
    *) verb=question input='{HOOK_GROUP}' ;;
  esac
  (
    echo "$input" | sh -c 'echo $$ > "$1.pid"; exec {hook}' sh "$name" "$verb" > "$name.out"
    echo $? > "$name.status"
    mv "$name.status" "$name.done"
  ) &
done"#,
            sockets = machine.root.path().display(),
            dir = self.0.path().display(),
            hook = Self::command("$2").replace('\'', "\"")
        )
    }

    fn outcome(&self, name: &str) -> (String, serde_json::Value) {
        let path = |extension: &str| self.0.path().join(format!("{name}.{extension}"));
        wait_for("the hook command to end", || path("done").exists());
        let output = std::fs::read(path("out")).unwrap();
        (
            std::fs::read_to_string(path("done")).unwrap().trim().into(),
            serde_json::from_slice(&output).unwrap_or_default(),
        )
    }

    fn kill(&self, name: &str) {
        let pid = std::fs::read_to_string(self.0.path().join(format!("{name}.pid"))).unwrap();
        kill(
            Pid::from_raw(pid.trim().parse().unwrap()),
            nix::sys::signal::Signal::SIGKILL,
        )
        .unwrap();
    }
}

impl Pane {
    /// The next message about questions. The broker reports the pane's status in between.
    fn question_message(&mut self) -> BrokerToServerMsg {
        loop {
            let message = self.message();
            if matches!(
                message,
                BrokerToServerMsg::QuestionOffered { .. }
                    | BrokerToServerMsg::QuestionsCurrent
                    | BrokerToServerMsg::QuestionClosed { .. }
                    | BrokerToServerMsg::QuestionAnswered { .. }
            ) {
                return message;
            }
        }
    }

    fn offered_any(&mut self) -> serde_json::Value {
        match self.question_message() {
            BrokerToServerMsg::QuestionOffered { question } => {
                assert_eq!(
                    (question.kind.as_str(), question.conversation.as_str()),
                    ("my-agent", "conversation")
                );
                serde_json::to_value(question).unwrap()
            },
            other => panic!("{other:?}"),
        }
    }

    fn offered(&mut self) -> String {
        let question = self.offered_any();
        assert_eq!(question["questions"][0]["id"], "q", "{question}");
        question["token"].as_str().unwrap().to_owned()
    }

    fn offered_tool(&mut self) -> String {
        let request = self.offered_any();
        assert_eq!(
            request["permission"],
            serde_json::json!({"kind":"tool","name":"Bash","input":{"command":"ls"}})
        );
        assert_eq!(request["questions"], serde_json::json!([]));
        request["token"].as_str().unwrap().to_owned()
    }

    fn answer(&mut self, token: &str) -> bool {
        self.answer_with(
            token,
            serde_json::json!({"q":{"choices":["Blue"],"text":null}}),
        )
    }

    fn answer_with(&mut self, token: &str, answer: serde_json::Value) -> bool {
        let answer = ServerToBrokerMsg::AnswerQuestion {
            token: token.to_owned(),
            answer,
        };
        write_control(&mut self.socket, &answer).unwrap();
        match self.question_message() {
            BrokerToServerMsg::QuestionAnswered {
                token: answered,
                delivered,
            } if answered == token => delivered,
            other => panic!("{other:?}"),
        }
    }
}

fn answered() -> (String, serde_json::Value) {
    (
        "0".into(),
        serde_json::json!({"outcome":"answered","answers":{"q":{"choices":["Blue"],"text":null}}}),
    )
}

#[test]
fn question_of_a_remote_hook_survives_an_outage_and_moves_with_the_pane() {
    let machine = Machine::new("600");
    let hooks = Hooks::new();
    let mut pane = Pane::open_as(&machine, &hooks.script(&machine), Knows::Permissions);
    assert_eq!(pane.question_message(), BrokerToServerMsg::QuestionsCurrent);
    pane.read_until("ready.");

    pane.type_line("direct");
    let direct = pane.offered();
    assert!(pane.answer(&direct));
    assert_eq!(hooks.outcome("direct"), answered());
    assert!(!pane.answer(&direct), "answered twice");

    // Asked before and during an outage.
    pane.type_line("before");
    let before = pane.offered();
    pane.type_line("gone");
    let gone = pane.offered();
    pane.socket.shutdown(std::net::Shutdown::Both).unwrap();
    hooks.kill("gone");
    assert_eq!(hooks.outcome("gone").1, serde_json::Value::Null);
    let (mut back, _) = pane.resume(&machine);
    // The broker may see the hook go only now.
    let mut open = vec![];
    loop {
        match back.question_message() {
            BrokerToServerMsg::QuestionOffered { question } => open.push(question.token),
            BrokerToServerMsg::QuestionsCurrent => break,
            other => panic!("{other:?}"),
        }
    }
    if open.contains(&gone) {
        let token = gone;
        assert_eq!(
            back.question_message(),
            BrokerToServerMsg::QuestionClosed { token }
        );
        open.pop();
    }
    assert_eq!(open, [before.as_str()]);

    // Another session takes the pane over, and answers.
    write_control(&mut back.socket, &ServerToBrokerMsg::Release).unwrap();
    while !matches!(back.message(), BrokerToServerMsg::Released) {}
    let (mut adopter, _) = back.resume_as(&machine, "adopter").unwrap();
    write_control(&mut adopter.socket, &ServerToBrokerMsg::Pong).unwrap();
    assert_eq!(adopter.offered(), before);
    assert_eq!(
        adopter.question_message(),
        BrokerToServerMsg::QuestionsCurrent
    );
    assert!(adopter.answer(&before));
    assert_eq!(hooks.outcome("before"), answered());

    // A hook that is stopped takes its question with it.
    adopter.type_line("stopped");
    let token = adopter.offered();
    hooks.kill("stopped");
    assert_eq!(
        adopter.question_message(),
        BrokerToServerMsg::QuestionClosed { token }
    );
    write_control(&mut adopter.socket, &ServerToBrokerMsg::Terminate).unwrap();
}

#[test]
fn question_of_a_remote_hook_is_unavailable_in_an_older_session_and_the_pane_goes_on() {
    let machine = Machine::new("600");
    let hooks = Hooks::new();
    let mut pane = Pane::open_as(&machine, &hooks.script(&machine), Knows::Permissions);
    assert_eq!(pane.question_message(), BrokerToServerMsg::QuestionsCurrent);
    pane.read_until("ready.");
    pane.type_line("adopted");
    pane.offered();
    write_control(&mut pane.socket, &ServerToBrokerMsg::Release).unwrap();
    while !matches!(pane.message(), BrokerToServerMsg::Released) {}

    // An older session adopts the pane. It does not know the messages, and must not get them.
    pane.knows = Knows::Nothing;
    let (mut older, _) = pane.resume_as(&machine, "older").unwrap();
    write_control(&mut older.socket, &ServerToBrokerMsg::Pong).unwrap();
    let (status, outcome) = hooks.outcome("adopted");
    assert_eq!(
        (status.as_str(), &outcome["outcome"]),
        ("1", &"withdrawn".into())
    );
    older.type_line("refused");
    let (status, outcome) = hooks.outcome("refused");
    assert_eq!(
        (status.as_str(), &outcome["outcome"]),
        ("1", &"unavailable".into())
    );
    assert!(outcome["message"].as_str().unwrap().contains("session"));

    write_control(&mut older.socket, &ServerToBrokerMsg::Terminate).unwrap();
    loop {
        match older.message() {
            BrokerToServerMsg::ChildExited { .. } => break,
            message => assert!(
                !format!("{message:?}").starts_with("Question"),
                "sent to an older session: {message:?}"
            ),
        }
    }
}

#[test]
fn question_from_outside_the_remote_pane_is_refused() {
    let machine = Machine::new("600");
    let hooks = Hooks::new();
    let mut pane = Pane::open_as(&machine, &hooks.script(&machine), Knows::Permissions);
    pane.read_until("ready.");
    let input = hooks.0.path().join("input");
    std::fs::write(&input, HOOK_GROUP).unwrap();
    // It has everything that a hook has, except for its place in the pane.
    let token = std::fs::read_to_string(hooks.0.path().join("token")).unwrap();
    assert_eq!(token.trim(), pane.token);
    let foreign = std::process::Command::new("/bin/sh")
        .args(["-c", &Hooks::command("question")])
        .env("YINZ_REMOTE_PANE_TOKEN", token.trim())
        .env("YINZ_SOCKET_DIR", machine.root.path())
        .env("HOME", machine.root.path())
        .stdin(std::fs::File::open(input).unwrap())
        .output()
        .unwrap();
    assert_eq!(foreign.status.code(), Some(1), "{foreign:?}");
    let outcome: serde_json::Value = serde_json::from_slice(&foreign.stdout).unwrap();
    assert_eq!(outcome["outcome"], "unavailable");
    assert!(outcome["message"]
        .as_str()
        .unwrap()
        .contains("running in the pane"));
    write_control(&mut pane.socket, &ServerToBrokerMsg::Terminate).unwrap();
}

fn ended(status: &str, outcome: &str) -> (String, serde_json::Value) {
    (status.into(), serde_json::json!({ "outcome": outcome }))
}

#[test]
fn permission_of_a_remote_hook_is_allowed_only_by_a_decision_for_it() {
    let machine = Machine::new("600");
    let hooks = Hooks::new();
    let mut pane = Pane::open_as(&machine, &hooks.script(&machine), Knows::Permissions);
    assert_eq!(pane.question_message(), BrokerToServerMsg::QuestionsCurrent);
    pane.read_until("ready.");

    pane.type_line("tool-allowed");
    let allowed = pane.offered_tool();
    assert!(pane.answer_with(&allowed, "allow".into()));
    assert_eq!(hooks.outcome("tool-allowed"), ended("0", "allowed"));

    // A repeated decision reaches nobody, and not the next request either.
    pane.type_line("tool-denied");
    let denied = pane.offered_tool();
    assert!(!pane.answer_with(&allowed, "allow".into()));
    assert!(pane.answer_with(&denied, "deny".into()));
    assert_eq!(hooks.outcome("tool-denied"), ended("1", "denied"));

    pane.type_line("tool-malformed");
    let malformed = pane.offered_tool();
    assert!(!pane.answer_with(&malformed, serde_json::json!({"allow":null})));
    assert_eq!(hooks.outcome("tool-malformed"), ended("1", "withdrawn"));

    // An outage decides nothing. The request is still open after it.
    pane.type_line("tool-outage");
    let outage = pane.offered_tool();
    pane.socket.shutdown(std::net::Shutdown::Both).unwrap();
    let (mut back, _) = pane.resume(&machine);
    assert_eq!(back.offered_tool(), outage);
    assert_eq!(back.question_message(), BrokerToServerMsg::QuestionsCurrent);
    assert!(!hooks.0.path().join("tool-outage.done").exists());
    hooks.kill("tool-outage");
    let token = outage.clone();
    assert_eq!(
        back.question_message(),
        BrokerToServerMsg::QuestionClosed { token }
    );
    assert!(!back.answer_with(&outage, "allow".into()));
    let (status, printed) = hooks.outcome("tool-outage");
    assert_ne!(status, "0");
    assert_eq!(printed, serde_json::Value::Null);
    write_control(&mut back.socket, &ServerToBrokerMsg::Terminate).unwrap();
}

#[test]
fn permission_of_a_remote_hook_ends_in_a_session_that_knows_only_questions() {
    let machine = Machine::new("600");
    let hooks = Hooks::new();
    let mut pane = Pane::open_as(&machine, &hooks.script(&machine), Knows::Permissions);
    assert_eq!(pane.question_message(), BrokerToServerMsg::QuestionsCurrent);
    pane.read_until("ready.");
    pane.type_line("tool-adopted");
    pane.offered_tool();
    pane.type_line("kept");
    let kept = pane.offered();
    write_control(&mut pane.socket, &ServerToBrokerMsg::Release).unwrap();
    while !matches!(pane.message(), BrokerToServerMsg::Released) {}

    // It takes the pane over. `offered` fails on anything but a question.
    pane.knows = Knows::Questions;
    let (mut older, _) = pane.resume_as(&machine, "older").unwrap();
    write_control(&mut older.socket, &ServerToBrokerMsg::Pong).unwrap();
    assert_eq!(older.offered(), kept);
    assert_eq!(
        older.question_message(),
        BrokerToServerMsg::QuestionsCurrent
    );
    assert_eq!(hooks.outcome("tool-adopted"), ended("1", "withdrawn"));

    // It is attached when the hook asks.
    older.type_line("tool-refused");
    let (status, outcome) = hooks.outcome("tool-refused");
    assert_eq!(
        (status.as_str(), &outcome["outcome"]),
        ("1", &"unavailable".into())
    );
    assert!(outcome["message"]
        .as_str()
        .unwrap()
        .contains("cannot show permission requests"));

    // Its questions work as before, and nothing of the refused request came in between.
    assert!(older.answer(&kept));
    assert_eq!(hooks.outcome("kept"), answered());
    older.type_line("asked");
    let asked = older.offered();
    assert!(older.answer(&asked));
    assert_eq!(hooks.outcome("asked"), answered());
    write_control(&mut older.socket, &ServerToBrokerMsg::Terminate).unwrap();
}
