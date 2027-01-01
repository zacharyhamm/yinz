//! The choice between the tunnel and `ssh -L`, with a stub `ssh` and a scripted helper. No UDP is
//! involved: src/unit/remote_tunnel_attach.rs runs the real relay and helper.
use super::*;
use crate::remote_failure::{ConnectionFailure, FailureKind};
use crate::remote_sessions::{
    prepare_remote, Endpoint, PreparedRemote, QuicTunnel, RemoteTarget, TunnelStatus,
};
use nix::{
    errno::Errno,
    sys::wait::{waitpid, WaitPidFlag},
    unistd::Pid,
};
use std::{path::PathBuf, sync::atomic::Ordering};
use yinz_ipc::ipc::{ClientToServerMsg, IpcRecv, IpcSenderWithContext, ServerToClientMsg};
use yinz_test_support::{default_timeout, write_warm_script};

const HOST: &str = "alias";
const FINGERPRINT: &str = "02b0000000000000000000000000000000000000000000000000000000000000";
const LOOPBACK: &str = "hostname 127.0.0.1\naddressfamily any\n";
/// What a release that predates the relay answers.
const OLDER: &str = "echo \"error: unrecognized subcommand 'remote-relay'\" >&2; \
                     echo 'Usage: yinz [OPTIONS] [COMMAND]' >&2; exit 2";
/// Every child of an attempt.
const CHILDREN: [&str; 4] = ["config", "relay", "helper", "forward"];

/// How the session behind a forward answers a probe.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Session {
    Answers,
    HangsUp,
    Stalls,
}

/// A stub host. `ssh` logs the kind and arguments of each call and then runs the script of its kind:
/// `config` for `-G`, `relay` for the relay command and `forward` for `-L`. The helper logs too.
struct Stub {
    dir: tempfile::TempDir,
    env: EnvironmentVariables,
}

impl Stub {
    fn new() -> Self {
        // The canonical macOS TMPDIR can leave too little room for the client socket name.
        let dir = tempfile::Builder::new()
            .prefix("yqt-")
            .tempdir_in("/tmp")
            .unwrap();
        let root = dir.path().canonicalize().unwrap();
        let common = format!(
            r#"PATH=/usr/bin:/bin
dir='{}'
start() {{
  printf '%s %s\n' "$1" "$2" >> "$dir/calls"
  echo $$ > "$dir/$1.pid.part"; mv "$dir/$1.pid.part" "$dir/$1.pid"
}}
serve() {{ printf %s "$1" > "$dir/serve.part"; mv "$dir/serve.part" "$dir/serve"; }}
"#,
            root.display()
        );
        write_warm_script(
            &root.join("ssh"),
            &format!(
                r#"{common}
case " $* " in
  *" -G "*) kind=config ;;
  *" -L "*) kind=forward ;;
  *"'yinz' 'remote-relay' "*) kind=relay ;;
  *"'yinz' 'remote-session' "*) kind=bootstrap ;;
  *) kind=other ;;
esac
start $kind "$*"
if [ $kind = forward ]; then
  while [ "$1" != -L ]; do shift; done
  serve "${{2%%:*}}"
fi
. "$dir/$kind""#
            ),
        );
        write_warm_script(
            &root.join("yinz"),
            &format!(
                r#"{common}
start helper "$*"
read -r identity
printf '%s\n' "$identity" > "$dir/identity"
while [ "$1" != --socket ]; do shift; done
socket=$2
. "$dir/helper""#
            ),
        );
        let env = EnvironmentVariables::from_data(
            [("PATH".into(), root.to_str().unwrap().into())].into(),
        );
        let stub = Self { dir, env };
        let endpoint = Endpoint {
            session_name: "work".into(),
            socket: "/remote/socket".into(),
            yinz_version: VERSION.into(),
            build_version: None,
            contract_version: CLIENT_SERVER_CONTRACT_VERSION,
            bootstrap_version: REMOTE_BOOTSTRAP_VERSION,
            supports_quic_keep_alive: true,
        };
        let endpoint = serde_json::to_string(&endpoint).unwrap();
        stub.script("bootstrap", &format!("echo '{endpoint}'"));
        stub.script("config", &format!("printf '{LOOPBACK}'"));
        stub.script(
            "relay",
            &format!(
                "echo '{{\"port\":60001,\"fingerprint\":\"{FINGERPRINT}\"}}'\n\
                 read -r answer; echo \"$answer\" > \"$dir/answer\""
            ),
        );
        stub.script(
            "helper",
            "serve \"$socket\"; while [ ! -S \"$socket\" ]; do sleep 0.01; done\n\
             echo ready; read -r end; : > \"$dir/closed\"",
        );
        stub.script("forward", "exec sleep 1000");
        stub
    }

    fn with(kind: &str, script: &str) -> Self {
        let stub = Self::new();
        stub.script(kind, script);
        stub
    }

    fn script(&self, kind: &str, script: &str) {
        std::fs::write(self.root().join(kind), script).unwrap();
    }

    fn root(&self) -> PathBuf {
        self.dir.path().canonicalize().unwrap()
    }

    fn read(&self, name: &str) -> Option<String> {
        std::fs::read_to_string(self.root().join(name)).ok()
    }

    /// The kind and arguments of each call.
    fn calls(&self) -> Vec<(String, String)> {
        let calls = self.read("calls").unwrap_or_default();
        calls
            .lines()
            .map(|call| {
                let (kind, args) = call.split_once(' ').unwrap();
                (kind.to_owned(), args.to_owned())
            })
            .collect()
    }

    fn kinds(&self) -> Vec<String> {
        self.calls().into_iter().map(|(kind, _)| kind).collect()
    }

    fn assert_reaped(&self, kinds: &[&str]) {
        for kind in kinds {
            let Some(pid) = self.read(&format!("{kind}.pid")) else {
                continue;
            };
            let pid = Pid::from_raw(pid.trim().parse().unwrap());
            assert_eq!(
                waitpid(pid, Some(WaitPidFlag::WNOHANG)),
                Err(Errno::ECHILD),
                "{kind} is left"
            );
        }
    }

    fn assert_released(&self) {
        self.assert_reaped(&CHILDREN);
        let sockets: Vec<_> = std::fs::read_dir(self.root().join("client"))
            .map(|entries| entries.map(|entry| entry.unwrap().path()).collect())
            .unwrap_or_default();
        assert_eq!(sockets, Vec::<PathBuf>::new());
    }

    /// Prepare through the tunnel, or without one, while a session serves whichever forward starts.
    fn prepare_until(
        &self,
        tunnel: bool,
        session: Session,
        deadline: Instant,
        cancelled: &AtomicBool,
    ) -> Result<PreparedRemote> {
        let done = AtomicBool::new(false);
        let helper = self.root().join("yinz");
        std::thread::scope(|scope| {
            scope.spawn(|| self.serve(session, &done));
            let prepared = prepare_remote(
                &self.root().join("sessions"),
                HOST,
                RemoteTarget::Attach("work".into()),
                tunnel.then_some(QuicTunnel {
                    helper: &helper,
                    keep_alive: "1251".parse().unwrap(),
                }),
                &self.env,
                deadline,
                cancelled,
            );
            done.store(true, Ordering::Release);
            prepared
        })
    }

    fn prepare(&self, session: Session) -> Result<PreparedRemote> {
        self.prepare_until(true, session, later(), &AtomicBool::new(false))
    }

    /// Listen where a child asked for it, until `done`.
    fn serve(&self, session: Session, done: &AtomicBool) {
        let mut listener = None;
        let mut held = Vec::new();
        while !done.load(Ordering::Acquire) {
            if listener.is_none()
                && let Some(socket) = self.read("serve")
            {
                let bound = std::os::unix::net::UnixListener::bind(socket).unwrap();
                bound.set_nonblocking(true).unwrap();
                listener = Some(bound);
            }
            match listener.as_ref().map(|listener| listener.accept()) {
                Some(Ok((stream, _))) => {
                    stream.set_nonblocking(false).unwrap();
                    match session {
                        Session::Answers => answer(stream),
                        Session::HangsUp => drop(stream),
                        Session::Stalls => {
                            std::fs::write(self.root().join("probed"), "").unwrap();
                            held.push(stream);
                        },
                    }
                },
                _ => std::thread::park_timeout(Duration::from_millis(5)),
            }
        }
    }
}

/// Answer one probe. A readiness check only connects and hangs up.
fn answer(stream: std::os::unix::net::UnixStream) {
    let stream: interprocess::local_socket::Stream =
        interprocess::os::unix::uds_local_socket::Stream::from(stream).into();
    let mut sender = IpcSenderWithContext::<ServerToClientMsg>::new(stream);
    let mut receiver = sender.get_receiver::<ClientToServerMsg>().unwrap();
    if let IpcRecv::Msg(ClientToServerMsg::ConnStatus, _) = receiver.recv_client_msg() {
        sender
            .send_server_msg(ServerToClientMsg::Connected {
                native_render_revision: None,
                warp_companions: false,
                warp_held_terminals: false,
                warp_agent_tracking: false,
                warp_pane_metadata: false,
                warp_terminal_state: 0,
                signal_quit: false,
                window_visibility: false,
                update_protocol: 0,
                server_version: String::new(),
                server_host: String::new(),
            })
            .unwrap();
    }
}

fn later() -> Instant {
    Instant::now() + default_timeout()
}

fn category(error: &anyhow::Error) -> Option<BootstrapCategory> {
    error
        .downcast_ref::<BootstrapError>()
        .map(|error| error.category)
}

#[test]
fn a_tunnel_takes_the_place_of_the_ssh_forward() {
    let stub = Stub::new();
    let prepared = stub.prepare(Session::Answers).unwrap();
    let calls = stub.calls();
    assert_eq!(stub.kinds(), ["bootstrap", "config", "relay", "helper"]);
    let [_, (_, config), (_, relay), (_, helper)] = &calls[..] else {
        unreachable!();
    };
    assert!(config.ends_with(" -G -- alias"), "{config}");
    let identity = Identity::from_secret_line(stub.read("identity").unwrap().trim_end()).unwrap();
    assert!(
        relay.ends_with(&format!(
            " -o StdinNull=no -T -- alias 'yinz' 'remote-relay' '--client-version' '{VERSION}' \
             '--contract-version' '{CLIENT_SERVER_CONTRACT_VERSION}' \
             '--bootstrap-version' '{REMOTE_BOOTSTRAP_VERSION}' \
             '--client-fingerprint' '{}' '--keep-alive-ms' '1251' '--' 'work'",
            identity.fingerprint()
        )),
        "{relay}"
    );
    assert_eq!(
        *helper,
        format!(
            "remote-tunnel --relay 127.0.0.1:60001 --relay-fingerprint {FINGERPRINT} --keep-alive-ms 1251 --socket {}",
            prepared.socket().display()
        )
    );
    // The private key goes through the pipe only.
    let secret = identity.to_secret_line();
    let key = secret.split_once(' ').unwrap().1;
    assert!(!stub.read("calls").unwrap().contains(&key[..32]));
    // The relay was let go before the attachment was handed over, and its SSH has ended.
    assert_eq!(stub.read("answer").as_deref(), Some("keep\n"));
    stub.assert_reaped(&["config", "relay"]);
    assert!(stub.read("closed").is_none());
    assert_eq!(prepared.tunnel_status(), Some(TunnelStatus::InContact));
    assert!(prepared.over_quic());
    assert_eq!(
        prepared.tunnel_contact().unwrap().1,
        Duration::from_millis(4000)
    );

    drop(prepared);
    assert!(stub.read("closed").is_some(), "the helper was killed");
    stub.assert_released();
}

#[test]
fn a_host_without_keep_alive_support_uses_legacy_quic_on_both_ends() {
    let stub = Stub::new();
    let bootstrap = stub.read("bootstrap").unwrap();
    stub.script(
        "bootstrap",
        &bootstrap.replace(",\"supports_quic_keep_alive\":true", ""),
    );
    let prepared = stub.prepare(Session::Answers).unwrap();
    assert_eq!(stub.kinds(), ["bootstrap", "config", "relay", "helper"]);
    let calls = stub.calls();
    assert!(!calls[2].1.contains("--keep-alive-ms"));
    assert!(calls[3].1.contains("--keep-alive-ms 500 "));
    assert_eq!(prepared.tunnel_contact().unwrap().1, Duration::from_secs(3));
    drop(prepared);
    stub.assert_released();
}

/// A launcher from before the relay was held has exited by the time it is told to keep it.
#[test]
fn a_relay_command_that_does_not_wait_is_accepted() {
    let stub = Stub::with(
        "relay",
        &format!("echo '{{\"port\":60001,\"fingerprint\":\"{FINGERPRINT}\"}}'"),
    );
    drop(stub.prepare(Session::Answers).unwrap());
    assert_eq!(stub.kinds(), ["bootstrap", "config", "relay", "helper"]);
    stub.assert_released();
}

/// The closed list of reasons, each with the calls before `ssh -L` and a part of what is logged.
#[test]
fn each_listed_reason_falls_back_to_ssh_for_the_same_session() {
    let relay_port = "echo 'YINZ_REMOTE_ERROR \"relay_port\"' >&2; \
                      echo 'Error: every port is in use' >&2; exit 1";
    let unreachable = "echo unreachable; echo 'Error: did not answer within 3s' >&2; exit 1";
    let cases = [
        (
            "config",
            "echo 'Bad configuration option: x' >&2; exit 255",
            "Bad configuration option",
        ),
        ("config", "echo 'user me'", "named no host"),
        (
            "config",
            "printf 'hostname yinz-test.invalid\\naddressfamily any\\n'",
            "yinz-test.invalid",
        ),
        (
            "config",
            "printf 'hostname 127.0.0.1\\naddressfamily inet6\\n'",
            "127.0.0.1",
        ),
        ("relay", OLDER, "has no QUIC relay"),
        ("relay", relay_port, "every port is in use"),
        ("helper", unreachable, "did not answer within 3s"),
        // Takes the whole limit for a helper that reports nothing.
        ("helper", "read -r end", "reported nothing"),
    ];
    std::thread::scope(|scope| {
        for (kind, script, expected) in cases {
            scope.spawn(move || {
                let stub = Stub::with(kind, script);
                let cancelled = AtomicBool::new(false);
                let sockets = stub.root().join("sessions");
                let helper = stub.root().join("yinz");
                let tunnel = Tunnel {
                    sockets: &sockets,
                    host: HOST,
                    session: "work",
                    helper: &helper,
                    keep_alive: Some(QuicKeepAlive::default()),
                    env: &stub.env,
                    cancelled: &cancelled,
                    deadline: later(),
                };
                let Stage::Fallback(reason) = tunnel.attempt().unwrap() else {
                    panic!("{script:?} did not fall back");
                };
                assert!(reason.contains(expected), "{script:?}: {reason}");
                // The relay and the helper are gone before SSH takes over.
                stub.assert_released();
                std::fs::remove_file(stub.root().join("calls")).unwrap();

                let prepared = stub.prepare(Session::Answers).unwrap();
                let mut kinds = vec!["bootstrap", "config", "relay", "helper"];
                kinds.truncate(kinds.iter().position(|other| *other == kind).unwrap() + 1);
                kinds.push("forward");
                assert_eq!(stub.kinds(), kinds, "{script:?}");
                assert_eq!(stub.read("answer"), None, "{script:?}");
                let calls = stub.calls();
                let (_, forward) = calls.last().unwrap();
                assert!(forward.contains(":/remote/socket "), "{forward}");
                stub.assert_reaped(&["config", "relay", "helper"]);
                assert_eq!(prepared.tunnel_status(), None, "{script:?}");
                assert!(!prepared.over_quic());
                drop(prepared);
                stub.assert_released();
            });
        }
    });
}

#[test]
fn every_other_failure_is_an_error_and_starts_no_forward() {
    use BootstrapCategory::{Configuration, Permission, SessionMissing};
    let endpoint = |fingerprint: &str| {
        format!("echo '{{\"port\":60001,\"fingerprint\":\"{fingerprint}\"}}'; read -r answer")
    };
    let short = endpoint(&FINGERPRINT[1..]);
    let ends_early = format!(
        "{}; echo 'the relay ended' >&2; exit 1",
        endpoint(FINGERPRINT)
    );
    let cases = [
        // The helper found another certificate, or the relay rejected its own.
        (
            "helper",
            "echo refused; echo 'Error: TLS rejected the relay' >&2; exit 1",
            Some(Permission),
            FailureKind::Permanent,
            "TLS rejected the relay",
        ),
        (
            "helper",
            "echo 'Error: Failed to bind the tunnel socket' >&2; exit 1",
            None,
            FailureKind::Retryable,
            "Failed to bind the tunnel socket",
        ),
        (
            "helper",
            "echo nonsense; exit 0",
            None,
            FailureKind::Retryable,
            "nonsense",
        ),
        (
            "relay",
            "echo 'user@host: Permission denied (publickey).' >&2; exit 255",
            None,
            FailureKind::Permanent,
            "Permission denied (publickey)",
        ),
        (
            "relay",
            "echo 'Host key verification failed.' >&2; exit 255",
            None,
            FailureKind::Permanent,
            "Host key verification failed.",
        ),
        (
            "relay",
            "echo 'YINZ_REMOTE_ERROR \"compatibility\"' >&2; \
             echo 'Error: Yinz compatibility mismatch: contract 9' >&2; exit 1",
            None,
            FailureKind::Permanent,
            "contract 9",
        ),
        (
            "relay",
            "echo 'YINZ_REMOTE_ERROR \"session_missing\"' >&2; \
             echo 'Error: remote session \"work\" does not exist' >&2; exit 1",
            Some(SessionMissing),
            FailureKind::Permanent,
            "does not exist",
        ),
        (
            "relay",
            "echo 'YINZ_REMOTE_ERROR \"other\"' >&2; \
             echo 'Error: the relay was not ready within 10s' >&2; exit 1",
            None,
            FailureKind::Retryable,
            "not ready within 10s",
        ),
        // Only clap's own refusal of this subcommand shows that the host has no relay.
        (
            "relay",
            "echo \"unrecognized subcommand 'remote-relay'\" >&2; exit 1",
            None,
            FailureKind::Permanent,
            "unrecognized subcommand",
        ),
        (
            "relay",
            "echo welcome; read -r answer",
            Some(Configuration),
            FailureKind::Permanent,
            "invalid QUIC relay endpoint",
        ),
        (
            "relay",
            "exit 0",
            Some(Configuration),
            FailureKind::Permanent,
            "invalid QUIC relay endpoint",
        ),
        (
            "relay",
            &short,
            Some(Configuration),
            FailureKind::Permanent,
            "invalid QUIC relay endpoint",
        ),
        // Its session answers, but the launcher does not let go of the relay.
        (
            "relay",
            &ends_early,
            None,
            FailureKind::Retryable,
            "the relay ended",
        ),
    ];
    std::thread::scope(|scope| {
        for (kind, script, expected, failure, text) in cases {
            scope.spawn(move || {
                let stub = Stub::with(kind, script);
                let error = stub.prepare(Session::Answers).unwrap_err();
                assert!(format!("{error:#}").contains(text), "{script:?}: {error:#}");
                assert_eq!(category(&error), expected, "{script:?}: {error:#}");
                let classified = ConnectionFailure::classify(error, &AtomicBool::new(false));
                assert_eq!(classified.kind, failure, "{script:?}");
                let kinds = stub.kinds();
                assert_eq!(kinds[..3], ["bootstrap", "config", "relay"], "{script:?}");
                assert!(
                    !kinds[3..]
                        .iter()
                        .any(|kind| ["bootstrap", "forward"].contains(&kind.as_str())),
                    "{script:?}: {kinds:?}"
                );
                stub.assert_released();
            });
        }
    });
}

#[test]
fn a_session_that_does_not_answer_through_the_tunnel_is_an_error() {
    let stub = Stub::new();
    let error = stub.prepare(Session::HangsUp).unwrap_err();
    assert!(
        format!("{error:#}")
            .contains("remote session \"work\" on alias is unreachable through the QUIC tunnel"),
        "{error:#}"
    );
    assert_eq!(stub.kinds(), ["bootstrap", "config", "relay", "helper"]);
    stub.assert_released();
}

/// The stages an attempt can be in, each held until the caller gives up: its script, and the file
/// that shows that it has begun.
const STAGES: [(&str, &str, &str); 4] = [
    ("config", "exec sleep 1000", "config.pid"),
    ("relay", "exec sleep 1000", "relay.pid"),
    ("helper", "read -r end", "helper.pid"),
    // The default script, with a session that never answers.
    ("forward", "exec sleep 1000", "probed"),
];

#[test]
fn cancelling_any_stage_returns_and_leaves_nothing() {
    std::thread::scope(|scope| {
        for (kind, script, begun) in STAGES {
            scope.spawn(move || {
                let stub = Stub::with(kind, script);
                let cancelled = AtomicBool::new(false);
                let error = std::thread::scope(|scope| {
                    scope.spawn(|| {
                        let deadline = later();
                        while stub.read(begun).is_none() && Instant::now() < deadline {
                            std::thread::park_timeout(Duration::from_millis(5));
                        }
                        cancelled.store(true, Ordering::Release);
                    });
                    stub.prepare_until(true, Session::Stalls, later(), &cancelled)
                        .unwrap_err()
                });
                assert!(
                    format!("{error:#}").contains("Interrupted while starting up"),
                    "{kind}: {error:#}"
                );
                assert!(!stub.kinds().contains(&"forward".to_owned()), "{kind}");
                stub.assert_released();
            });
        }
    });
}

#[test]
fn the_callers_deadline_ends_any_stage_and_is_no_reason_to_fall_back() {
    // Shorter than every stage's own limit, and long enough to reach the stage.
    const DEADLINE: Duration = Duration::from_secs(4);
    std::thread::scope(|scope| {
        for (kind, script, begun) in STAGES {
            scope.spawn(move || {
                let stub = Stub::with(kind, script);
                let started = Instant::now();
                let error = stub
                    .prepare_until(
                        true,
                        Session::Stalls,
                        started + DEADLINE,
                        &AtomicBool::new(false),
                    )
                    .unwrap_err();
                let elapsed = started.elapsed();
                assert!(stub.read(begun).is_some(), "{kind}: {error:#}");
                // A helper gets 1.5 s to close.
                assert!(elapsed < Duration::from_secs(9), "{kind}: {elapsed:?}");
                assert!(!stub.kinds().contains(&"forward".to_owned()), "{kind}");
                stub.assert_released();
            });
        }
    });
}

#[test]
fn without_a_tunnel_the_ssh_command_lines_are_unchanged() {
    let stub = Stub::new();
    let prepared = stub
        .prepare_until(false, Session::Answers, later(), &AtomicBool::new(false))
        .unwrap();
    let options = "-o BatchMode=yes -o ControlMaster=no -o ControlPath=none -o ControlPersist=no \
                   -o ForkAfterAuthentication=no -o ExitOnForwardFailure=no \
                   -o ServerAliveInterval=15 -o ServerAliveCountMax=3";
    let bootstrap = format!(
        "{options} -T -- alias 'yinz' 'remote-session' '--client-version' '{VERSION}' \
         '--contract-version' '{CLIENT_SERVER_CONTRACT_VERSION}' \
         '--bootstrap-version' '{REMOTE_BOOTSTRAP_VERSION}' '--' 'work'"
    );
    let forward = format!(
        "{options} -o StdinNull=no -o Compression=yes -T -L {}:/remote/socket -- alias exec cat",
        prepared.socket().display()
    );
    assert_eq!(
        stub.calls(),
        [
            ("bootstrap".to_owned(), bootstrap),
            ("forward".to_owned(), forward)
        ]
    );
    drop(prepared);
    stub.assert_released();
}

#[test]
fn the_destination_is_what_ssh_would_connect_to() {
    let parse = |text| Destination::parse(text);
    let named = |name: &str, ipv6| {
        Some(Destination {
            name: name.to_owned(),
            ipv6,
        })
    };
    assert_eq!(
        parse("user me\nhostname box.tail1234.ts.net\nport 22\naddressfamily any\n"),
        named("box.tail1234.ts.net", None)
    );
    assert_eq!(
        parse("addressfamily inet\nhostname box\n"),
        named("box", Some(false))
    );
    assert_eq!(
        parse("hostname ::1\naddressfamily inet6\n"),
        named("::1", Some(true))
    );
    // `canonicalizehostname` and the like are other settings.
    assert_eq!(parse("canonicalizehostname false\nhostname \n"), None);
    assert_eq!(parse(""), None);

    let address = |name, ipv6| named(name, ipv6).unwrap().resolve().unwrap();
    assert_eq!(address("192.0.2.1", None), "192.0.2.1".parse().ok());
    assert_eq!(address("::1", Some(true)), "::1".parse().ok());
    assert_eq!(address("192.0.2.1", Some(true)), None);
}
