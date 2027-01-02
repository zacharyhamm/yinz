//! How panes on several hosts share the table of ssh forwards, with a stand-in for `ssh`.

use super::*;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixListener;
use std::sync::mpsc;

/// An `ssh` first on `PATH` that reports every start on a fifo.
///
/// The destination says how it behaves: `unreachable` never gets anywhere, `refused` fails at
/// once, `gated` bootstraps only after [`Self::open_gate`], and any other host works. A forward
/// stays up until it is killed, and this process serves its local socket as the broker.
struct FakeSsh {
    dir: tempfile::TempDir,
    started: mpsc::Receiver<Started>,
}

#[derive(Debug, PartialEq)]
struct Started {
    kind: String,
    host: String,
    pid: i32,
}

impl FakeSsh {
    /// Changes this process's `PATH`, so call it only where `reexec_test` returned false.
    fn install() -> Self {
        Self::install_with_broker(None)
    }

    fn install_with_broker(broker: Option<PathBuf>) -> Self {
        let dir = tempfile::Builder::new()
            .prefix("yfwd-")
            .tempdir_in("/tmp")
            .unwrap();
        let [events, gate] = ["events", "gate"].map(|name| dir.path().join(name));
        for fifo in [&events, &gate] {
            assert!(Command::new("mkfifo").arg(fifo).status().unwrap().success());
        }
        let endpoint = serde_json::json!({
            "socket": "/remote/broker.sock",
            "protocol_version": REMOTE_PROTOCOL_VERSION,
            "yinz_version": "0.0.0-test",
        });
        yinz_test_support::write_warm_script(
            &dir.path().join("ssh"),
            &format!(
                r#"kind=forward; host=; spec=-; previous=
for arg; do
    [ "$arg" = --pty-broker ] && kind=bootstrap
    [ "$previous" = -- ] && host=$arg
    [ "$previous" = -L ] && spec=${{arg%%:*}}
    previous=$arg
done
echo "$kind $host $$ $spec" > '{events}'
[ "$kind" = forward ] && exec sleep 60
case $host in
    unreachable) exec sleep 60 ;;
    refused) echo 'Connection refused' >&2; exit 255 ;;
    gated) read -r _ < '{gate}' ;;
esac
echo '{endpoint}'"#,
                events = events.display(),
                gate = gate.display(),
            ),
        );
        let mut path = vec![dir.path().to_path_buf()];
        path.extend(std::env::split_paths(&std::env::var_os("PATH").unwrap()));
        #[expect(unsafe_code, reason = "the code under test looks ssh up on PATH")]
        // SAFETY: std's own lock covers every other Rust access, and no C code in these tests
        // reads the environment. The fixture's ssh is a separate process.
        unsafe {
            std::env::set_var("PATH", std::env::join_paths(path).unwrap())
        };

        let (started_tx, started) = mpsc::channel();
        // Open for writing as well, so the end of one writer is not the end of the fifo.
        let reader = std::fs::File::options()
            .read(true)
            .write(true)
            .open(&events)
            .unwrap();
        std::thread::spawn(move || {
            for line in BufReader::new(reader).lines().map_while(Result::ok) {
                let fields: Vec<_> = line.split(' ').collect();
                if fields[0] == "forward" {
                    if let Some(socket) = &broker {
                        std::os::unix::fs::symlink(socket, fields[3]).unwrap();
                    } else {
                        serve_empty_broker(UnixListener::bind(fields[3]).unwrap());
                    }
                }
                let _ = started_tx.send(Started {
                    kind: fields[0].to_owned(),
                    host: fields[1].to_owned(),
                    pid: fields[2].parse().unwrap(),
                });
            }
        });
        Self { dir, started }
    }

    fn hosts(&self) -> Arc<RemoteHosts> {
        Arc::new(RemoteHosts::new(self.dir.path().join("s")))
    }

    fn next_start(&self) -> Started {
        self.started
            .recv_timeout(yinz_test_support::default_timeout())
            .expect("ssh was not started")
    }

    /// The hosts bootstrapped so far, except by starts already taken from [`Self::next_start`].
    fn bootstraps(&self) -> Vec<String> {
        self.started
            .try_iter()
            .filter(|started| started.kind == "bootstrap")
            .map(|started| started.host)
            .collect()
    }

    fn open_gate(&self) {
        std::fs::File::options()
            .read(true)
            .write(true)
            .open(self.dir.path().join("gate"))
            .and_then(|mut gate| gate.write_all(b"\n").map(|()| std::mem::forget(gate)))
            .unwrap();
    }
}

/// A broker that greets every connection, holds no panes and cannot start any.
fn serve_empty_broker(listener: UnixListener) {
    std::thread::spawn(move || {
        for mut peer in listener.incoming().map_while(Result::ok) {
            std::thread::spawn(move || {
                while let Ok(Some(frame)) = protocol::read_frame(&mut peer) {
                    let reply = match frame.decode_control().unwrap() {
                        ServerToBrokerMsg::Hello { .. } => BrokerToServerMsg::HelloAck {
                            windows_input: false,
                            questions: false,
                            permissions: false,
                            protocol_version: REMOTE_PROTOCOL_VERSION,
                            yinz_version: "0.0.0-test".to_owned(),
                            checks_holders: true,
                        },
                        ServerToBrokerMsg::ListPanes => BrokerToServerMsg::PaneList {
                            entries: vec![],
                            incomplete: false,
                        },
                        ServerToBrokerMsg::Resume { .. } => BrokerToServerMsg::ResumeRefused {
                            kind: ResumeRefusal::Unknown,
                            reason: "no panes here".to_owned(),
                        },
                        ServerToBrokerMsg::Spawn { .. } => BrokerToServerMsg::SpawnFailed {
                            kind: SpawnFailureKind::Other,
                            message: "its interpreter is gone".to_owned(),
                        },
                        other => panic!("unexpected request: {other:?}"),
                    };
                    if protocol::write_control(&mut peer, &reply).is_err() {
                        return;
                    }
                }
            });
        }
    });
}

fn in_background<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> mpsc::Receiver<T> {
    let (done, result) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = done.send(work());
    });
    result
}

/// Well under [`BOOTSTRAP_TIMEOUT`], which is how long an unreachable host takes to fail.
const PROMPTLY: Duration = Duration::from_secs(10);

fn is_running(pid: i32) -> bool {
    nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), None).is_ok()
}

#[test]
fn list_and_adopt_retry_an_incomplete_search_without_a_resume() {
    use crate::pty_host::cli::{remote_adopt_payload, remote_list};
    use crate::pty_host::remote::recovery::pty_host_remote_recovery_tests::{
        Machine, StartedBy, ECHO,
    };

    if yinz_test_support::reexec_test() {
        return;
    }
    let machine = Machine::new();
    let token = "0123456789ab";
    let (held, _) = machine.start(StartedBy::Broker(token), ECHO);
    let ssh = FakeSsh::install_with_broker(Some(machine.broker()));
    let sockets = ssh.dir.path().join("s");
    for error in [
        remote_list(&sockets, "build", false).unwrap_err(),
        remote_adopt_payload(&sockets, "build", token).unwrap_err(),
    ] {
        let message = format!("{error:#}");
        for hint in [
            "incomplete",
            "yinz pty-host list --host build",
            "on build",
            "yinz pty-host list`",
            "yinz pty-host adopt ID",
        ] {
            assert!(message.contains(hint), "{message}");
        }
    }
    let other = "abcdeffedcba";
    machine.abandoned(StartedBy::Broker(other), ECHO);
    let pane = remote_adopt_payload(&sockets, "build", other).unwrap();
    assert_eq!(pane.remote.unwrap().pane_token, other);
    assert!(remote_list(&sockets, "build", true)
        .unwrap_err()
        .to_string()
        .contains("incomplete"));

    held.release();
    remote_list(&sockets, "build", false).unwrap();
    let pane = remote_adopt_payload(&sockets, "build", token).unwrap();
    assert_eq!(pane.remote.unwrap().pane_token, token);
}

#[test]
fn an_unreachable_host_delays_neither_other_hosts_nor_shutdown() {
    if yinz_test_support::reexec_test() {
        return;
    }
    let ssh = FakeSsh::install();
    let hosts = ssh.hosts();
    hosts.list_panes("cached").unwrap();
    assert_eq!(ssh.next_start().kind, "bootstrap");
    let forward = ssh.next_start();
    assert_eq!(forward.kind, "forward");

    // The second one waits for the first, and must not start an ssh of its own after it.
    let unreachable = [(); 2].map(|()| {
        let hosts = hosts.clone();
        in_background(move || hosts.list_panes("unreachable"))
    });
    let stuck = ssh.next_start();
    assert_eq!((&*stuck.kind, &*stuck.host), ("bootstrap", "unreachable"));

    for host in ["cached", "new"] {
        let hosts = hosts.clone();
        in_background(move || hosts.list_panes(host))
            .recv_timeout(PROMPTLY)
            .unwrap_or_else(|_| panic!("{host} waited for an ssh to another host"))
            .unwrap();
    }

    in_background({
        let hosts = hosts.clone();
        move || hosts.shutdown()
    })
    .recv_timeout(PROMPTLY)
    .expect("shutdown waited for an ssh that cannot connect");
    assert!(!is_running(forward.pid), "a forward outlived the session");
    for unreachable in unreachable {
        unreachable
            .recv_timeout(PROMPTLY)
            .expect("shutdown did not cancel the bootstrap")
            .unwrap_err();
    }
    assert!(!is_running(stuck.pid), "the cancelled ssh was not reaped");

    hosts.list_panes("late").unwrap_err();
    assert_eq!(
        ssh.bootstraps(),
        ["new"],
        "a session that has shut down started another ssh"
    );
}

#[test]
fn panes_opened_together_on_one_host_share_one_bootstrap() {
    if yinz_test_support::reexec_test() {
        return;
    }
    let ssh = FakeSsh::install();
    let hosts = ssh.hosts();
    let panes: Vec<_> = (0..4)
        .map(|_| {
            let hosts = hosts.clone();
            in_background(move || hosts.list_panes("gated"))
        })
        .collect();
    assert_eq!(ssh.next_start().kind, "bootstrap");
    ssh.open_gate();
    for pane in panes {
        pane.recv_timeout(PROMPTLY).unwrap().unwrap();
    }
    assert_eq!(ssh.bootstraps(), Vec::<String>::new());
    hosts.shutdown();
}

#[test]
fn a_host_that_cannot_be_bootstrapped_is_tried_once_per_attempt() {
    if yinz_test_support::reexec_test() {
        return;
    }
    let ssh = FakeSsh::install();
    let hosts = ssh.hosts();
    let target = SshTarget::new("refused", SshOptions::default());
    let error = hosts
        .try_resume_target(&target, "token", 0, "owner")
        .map(drop);
    assert!(format!("{:#}", error.unwrap_err()).contains("Connection refused"));
    assert_eq!(ssh.next_start().host, "refused");
    // Reported by its own start, so everything the attempt started has been reported before it.
    hosts.list_panes("after").unwrap();
    assert_eq!(ssh.bootstraps(), ["after"]);
    hosts.shutdown();
}

/// Several panes notice a stale forward at different moments. The later ones must not take down
/// the replacement that the first one has already built.
#[test]
fn a_pane_that_failed_on_an_old_forward_keeps_its_replacement() {
    if yinz_test_support::reexec_test() {
        return;
    }
    let ssh = FakeSsh::install();
    let hosts = ssh.hosts();
    let target = SshTarget::new("host", SshOptions::default());
    let [first, second] = [(); 2].map(|()| hosts.connect(&target).unwrap().forward);
    hosts.forget_forward(&target, &first);
    let replacement = hosts.connect(&target).unwrap();
    assert!(!replacement.reused, "the stale forward was not replaced");

    hosts.forget_forward(&target, &second);
    let reused = hosts.connect(&target).unwrap();
    assert!(reused.reused);
    assert!(reused.forward.ptr_eq(&replacement.forward));
    hosts.shutdown();
}

/// Every pane of the session on that host reads through the forward, so an answer about one
/// command must not end it.
#[test]
fn a_command_that_cannot_start_leaves_the_hosts_forward_alone() {
    if yinz_test_support::reexec_test() {
        return;
    }
    let ssh = FakeSsh::install();
    let hosts = ssh.hosts();
    hosts.list_panes("host").unwrap();
    assert_eq!(ssh.next_start().kind, "bootstrap");
    let forward = ssh.next_start();
    assert_eq!(forward.kind, "forward");

    let command = RunCommand {
        command: "/srv/report.py".into(),
        ..Default::default()
    };
    let error = hosts
        .open_pane_with_env("host", &command, None, TerminalId::new(1), vec![])
        .map(drop)
        .unwrap_err();
    assert!(
        format!("{error:#}").contains("its interpreter is gone"),
        "{error:#}"
    );
    // Reported by its own start, so everything the refused pane started has been reported before.
    hosts.list_panes("after").unwrap();
    assert_eq!(
        ssh.bootstraps(),
        ["after"],
        "the refused command cost the host a new ssh connection"
    );
    assert!(
        is_running(forward.pid),
        "the refused command ended the forward that other panes use"
    );
    hosts.shutdown();
}
