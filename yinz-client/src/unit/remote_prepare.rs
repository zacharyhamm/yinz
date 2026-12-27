//! `prepare_remote` and the shared discovery selection, through a stub `ssh` on the configured
//! environment's `PATH`. The process environment is never changed.
use super::*;
use crate::remote_failure::{BootstrapCategory, BootstrapError};
use nix::{
    errno::Errno,
    sys::wait::{waitpid, WaitPidFlag},
    unistd::Pid,
};
use std::sync::atomic::AtomicBool;
use yinz_cli::{
    session_picker::{Destination, PickerRow},
    sessions::SessionListing::{self, Denied, Running, Unresponsive},
};
use yinz_test_support::{default_timeout, write_warm_script, Watched};

const HOST: &str = "host";
const MISSING: &str =
    "remote session \"work\" does not exist; use --create to create or resurrect it";

fn rows(sessions: &[(&str, SessionListing)]) -> Vec<PickerRow> {
    sessions
        .iter()
        .map(|(name, listing)| PickerRow {
            label: format!("{HOST} / {name}"),
            destination: Some(Destination::Remote {
                host: HOST.into(),
                name: (*name).into(),
            }),
            age: Duration::ZERO,
            listing: *listing,
            current: false,
            status: None,
        })
        .collect()
}

/// A stub `ssh` that logs each invocation, answers discovery from `sessions.json` unless a
/// `discovery` script exits first, runs `bootstrap` for `remote-session`, and records then holds
/// any `-L` forward.
struct Stub {
    dir: tempfile::TempDir,
    env: EnvironmentVariables,
}

impl Stub {
    fn new(bootstrap: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        write_warm_script(
            &root.join("ssh"),
            &format!(
                r#"PATH=/usr/bin:/bin
dir='{dir}'
printf '%s\n' "$*" >> "$dir/calls"
case "$*" in
  *" -L "*) echo $$ > "$dir/forward.pid"; exec sleep 1000 ;;
  *"'yinz' 'remote-sessions' "*) [ -f "$dir/discovery" ] && . "$dir/discovery"; cat "$dir/sessions.json"; exit 0 ;;
  *"'yinz' 'remote-session' "*) {bootstrap} ;;
esac
exit 99"#,
                dir = root.display(),
            ),
        );
        let env = EnvironmentVariables::from_data(
            [("PATH".into(), root.to_str().unwrap().into())].into(),
        );
        Self { dir, env }
    }

    fn root(&self) -> PathBuf {
        self.dir.path().canonicalize().unwrap()
    }

    /// The session socket directory; forwards listen in its sibling `client`.
    fn sockets(&self) -> PathBuf {
        self.root().join("sessions")
    }

    fn sessions(&self, sessions: &[(&str, SessionListing)]) {
        let list = SessionList {
            yinz_version: VERSION.into(),
            build_version: Some(VERSION.into()),
            contract_version: CLIENT_SERVER_CONTRACT_VERSION,
            bootstrap_version: REMOTE_BOOTSTRAP_VERSION,
            sessions: sessions
                .iter()
                .map(|(name, listing)| ((*name).into(), Duration::ZERO, *listing))
                .collect(),
        };
        std::fs::write(
            self.root().join("sessions.json"),
            serde_json::to_vec(&list).unwrap(),
        )
        .unwrap();
    }

    fn endpoint(&self, name: &str) {
        let endpoint = Endpoint {
            session_name: name.into(),
            socket: "/remote/socket".into(),
            yinz_version: VERSION.into(),
            build_version: Some(VERSION.into()),
            contract_version: CLIENT_SERVER_CONTRACT_VERSION,
            bootstrap_version: REMOTE_BOOTSTRAP_VERSION,
            supports_quic_keep_alive: true,
        };
        std::fs::write(
            self.root().join("endpoint.json"),
            serde_json::to_vec(&endpoint).unwrap(),
        )
        .unwrap();
    }

    fn calls(&self) -> Vec<String> {
        std::fs::read_to_string(self.root().join("calls"))
            .map(|calls| calls.lines().map(str::to_owned).collect())
            .unwrap_or_default()
    }

    fn bootstraps(&self) -> Vec<String> {
        self.calls()
            .into_iter()
            .filter(|call| call.contains("'yinz' 'remote-session' "))
            .collect()
    }

    fn forward_pid(&self) -> Option<Pid> {
        std::fs::read_to_string(self.root().join("forward.pid"))
            .ok()
            .map(|pid| Pid::from_raw(pid.trim().parse().unwrap()))
    }

    /// Forward sockets left in the client tunnel directory.
    fn client_sockets(&self) -> Vec<PathBuf> {
        std::fs::read_dir(self.root().join("client"))
            .map(|entries| entries.map(|entry| entry.unwrap().path()).collect())
            .unwrap_or_default()
    }

    fn prepare(
        &self,
        target: RemoteTarget,
        deadline: Instant,
        cancelled: &AtomicBool,
    ) -> Result<PreparedRemote> {
        prepare_remote(
            &self.sockets(),
            HOST,
            target,
            None,
            &self.env,
            deadline,
            cancelled,
        )
    }
}

fn later() -> Instant {
    Instant::now() + default_timeout()
}

#[test]
fn bookmark_checks_batch_exact_names_and_refuse_partial_or_old_replies() {
    let stub = Stub::new("exit 98");
    let names = vec!["one two".to_owned(), "saved".to_owned(), "gone".to_owned()];
    let response = SessionChecks {
        yinz_version: VERSION.into(),
        contract_version: CLIENT_SERVER_CONTRACT_VERSION,
        bootstrap_version: REMOTE_BOOTSTRAP_VERSION,
        checks: names
            .iter()
            .cloned()
            .zip([
                Availability::Running,
                Availability::Saved,
                Availability::Absent,
            ])
            .collect(),
    };
    std::fs::write(
        stub.root().join("sessions.json"),
        serde_json::to_vec(&response).unwrap(),
    )
    .unwrap();
    let idle = AtomicBool::new(false);
    let result = check_remote_names(HOST, &names, &idle, &stub.env).unwrap();
    assert_eq!(result.checks, response.checks);
    let calls = stub.calls();
    assert_eq!(calls.len(), 1);
    assert!(
        calls[0].contains(r#"'--check-names' '["one two","saved","gone"]'"#),
        "{calls:?}"
    );
    assert!(check_remote_names(HOST, &names, &AtomicBool::new(true), &stub.env).is_err());
    assert!(check_remote_names(HOST, &["bad/name".into()], &idle, &stub.env).is_err());
    assert_eq!(stub.calls(), calls);
    let mut response = response;
    response.bootstrap_version += 1;
    let parse = |value: &SessionChecks| parse_checks(&names, &serde_json::to_vec(value).unwrap());
    assert!(parse(&response).is_err());
    response.bootstrap_version -= 1;
    response.checks.swap(0, 2);
    assert!(parse(&response).is_err());
    response.checks.pop();
    assert!(parse(&response).is_err());
    stub.sessions(&[]);
    assert!(check_remote_names(HOST, &names, &idle, &stub.env).is_err());
    assert!(stub.bootstraps().is_empty());
}

#[test]
fn discovery_selects_only_a_single_running_session() {
    for sessions in [
        vec![("work", Running)],
        vec![
            ("busy", Unresponsive),
            ("work", Running),
            ("denied", Denied),
        ],
    ] {
        assert_eq!(
            select_discovered(rows(&sessions)),
            Discovered::Only("work".into())
        );
    }
    assert_eq!(select_discovered(Vec::new()), Discovered::Empty);
    for sessions in [
        vec![("one", Running), ("two", Running)],
        vec![("busy", Unresponsive), ("denied", Denied)],
    ] {
        assert_eq!(
            select_discovered(rows(&sessions)),
            Discovered::Choose(rows(&sessions))
        );
    }
    assert_eq!(
        no_sessions_error(HOST).to_string(),
        "No active yinz sessions found on host. Start one with `yinz --remote host`."
    );
    let choice =
        session_choice_error(HOST, &rows(&[("one", Running), ("two", Running)])).to_string();
    assert_eq!(
        choice,
        "Specify a session name with `yinz attach --remote host SESSION`, or use a terminal to choose. Sessions on host: host / one, host / two"
    );
}

#[test]
fn preparation_refuses_before_starting_any_ssh() {
    let stub = Stub::new("exit 98");
    stub.sessions(&[("work", Running)]);
    let idle = AtomicBool::new(false);
    let cancelled = AtomicBool::new(true);
    let cases: [(RemoteTarget, &str, Instant, &AtomicBool, &str); 6] = [
        (
            RemoteTarget::Discover,
            HOST,
            later(),
            &cancelled,
            "Interrupted while starting up",
        ),
        (
            RemoteTarget::Discover,
            HOST,
            Instant::now(),
            &idle,
            "Remote attachment deadline expired",
        ),
        (
            RemoteTarget::Attach("work".into()),
            HOST,
            Instant::now(),
            &idle,
            "Remote attachment deadline expired",
        ),
        (
            RemoteTarget::Create("work".into()),
            "-oProxyCommand=true",
            later(),
            &idle,
            "validate SSH host",
        ),
        (
            RemoteTarget::Attach("bad/name".into()),
            HOST,
            later(),
            &idle,
            "validate remote session name",
        ),
        (
            RemoteTarget::New(Some("bell\u{7}".into())),
            HOST,
            later(),
            &idle,
            "validate remote session name",
        ),
    ];
    for (target, host, deadline, cancelled, expected) in cases {
        let error = prepare_remote(
            &stub.sockets(),
            host,
            target.clone(),
            None,
            &stub.env,
            deadline,
            cancelled,
        )
        .unwrap_err();
        assert!(
            format!("{error:#}").contains(expected),
            "{target:?}: {error:#}"
        );
        assert_eq!(stub.calls(), Vec::<String>::new(), "{target:?}");
    }
}

#[test]
fn discovery_without_a_single_running_session_creates_nothing() {
    let stub = Stub::new("exit 98");
    let idle = AtomicBool::new(false);
    stub.sessions(&[]);
    let error = stub
        .prepare(RemoteTarget::Discover, later(), &idle)
        .unwrap_err();
    assert_eq!(error.to_string(), no_sessions_error(HOST).to_string());
    stub.sessions(&[("one", Running), ("two", Running), ("busy", Unresponsive)]);
    let error = stub
        .prepare(RemoteTarget::Discover, later(), &idle)
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("yinz attach --remote host SESSION"),
        "{error}"
    );
    assert!(
        error.contains("host / one, host / two, host / busy"),
        "{error}"
    );
    let calls = stub.calls();
    assert_eq!(calls.len(), 2, "{calls:?}");
    assert!(
        calls
            .iter()
            .all(|call| call.contains("'yinz' 'remote-sessions' ")),
        "{calls:?}"
    );
    assert!(stub.client_sockets().is_empty());
}

#[test]
fn discovery_attaches_the_only_running_session_and_keeps_its_bootstrap_category() {
    let stub = Stub::new(&format!(
        r#"echo 'YINZ_REMOTE_ERROR "session_missing"' >&2; echo 'Error: {MISSING}' >&2; exit 1"#
    ));
    stub.sessions(&[("busy", Unresponsive), ("work", Running)]);
    let idle = AtomicBool::new(false);
    let error = stub
        .prepare(RemoteTarget::Discover, later(), &idle)
        .unwrap_err();
    let category = error
        .downcast_ref::<BootstrapError>()
        .map(|error| error.category);
    assert_eq!(
        category,
        Some(BootstrapCategory::SessionMissing),
        "{error:#}"
    );
    assert_eq!(error.to_string(), format!("{HOST} reported: {MISSING}"));
    let bootstraps = stub.bootstraps();
    assert_eq!(bootstraps.len(), 1, "{bootstraps:?}");
    assert!(bootstraps[0].ends_with(" '--' 'work'"), "{bootstraps:?}");
    assert!(
        !bootstraps[0].contains("--create") && !bootstraps[0].contains("--new"),
        "{bootstraps:?}"
    );
    assert_eq!(stub.forward_pid(), None);
    let calls = stub.calls();
    assert!(
        !calls.iter().any(|call| call.contains("Compression")),
        "{calls:?}"
    );
}

#[test]
fn unresponsive_bootstrap_keeps_retrying_when_the_name_matches_a_permanent_error() {
    use crate::remote_failure::{ConnectionFailure, FailureKind};
    let cancelled = AtomicBool::new(false);
    for name in ["administratively prohibited", "Yinz compatibility mismatch"] {
        let message = format!("remote session {name:?} is unresponsive; refusing to replace it");
        let stub = Stub::new(&format!(
            r#"echo 'YINZ_REMOTE_ERROR "unresponsive"' >&2; echo 'Error: {message}' >&2; exit 1"#
        ));
        let error = stub
            .prepare(RemoteTarget::Attach(name.into()), later(), &cancelled)
            .unwrap_err();
        let failure = ConnectionFailure::classify(error, &cancelled);
        assert_eq!(failure.kind, FailureKind::Retryable);
        assert_eq!(failure.diagnostic, format!("{HOST} reported: {message}"));
        assert_eq!(stub.calls().len(), 1, "only the requested bootstrap runs");
    }
}

#[test]
fn a_category_without_the_remote_error_line_is_a_generic_bootstrap_failure() {
    let stub = Stub::new(r#"echo 'YINZ_REMOTE_ERROR "session_missing"' >&2; exit 1"#);
    let idle = AtomicBool::new(false);
    let error = stub
        .prepare(RemoteTarget::Attach("work".into()), later(), &idle)
        .unwrap_err();
    assert!(
        error.downcast_ref::<BootstrapError>().is_none(),
        "{error:#}"
    );
    assert!(
        error
            .to_string()
            .starts_with(&format!("SSH bootstrap on {HOST} failed")),
        "{error:#}"
    );
}

#[test]
fn a_failed_discovery_keeps_ssh_diagnostics_and_the_suggested_action() {
    for (script, status, diagnostic) in [
        (
            "echo 'user@host: Permission denied (publickey).' >&2; exit 255",
            255,
            "user@host: Permission denied (publickey).",
        ),
        (
            "echo 'Host key verification failed.' >&2; exit 255",
            255,
            "Host key verification failed.",
        ),
        (
            "echo 'bash: line 1: yinz: command not found' >&2; exit 127",
            127,
            "bash: line 1: yinz: command not found",
        ),
    ] {
        let stub = Stub::new("exit 99");
        std::fs::write(stub.root().join("discovery"), script).unwrap();
        let idle = AtomicBool::new(false);
        let error = stub
            .prepare(RemoteTarget::Discover, later(), &idle)
            .unwrap_err();
        assert_eq!(
            format!("{error:#}"),
            format!(
                "SSH discovery on {HOST} failed (exit status: {status}). Check key/agent \
                 authentication and that compatible Yinz is on the remote PATH: {diagnostic}"
            ),
        );
        assert!(stub.bootstraps().is_empty(), "{:?}", stub.calls());
        assert_eq!(stub.forward_pid(), None);
    }
}

#[test]
fn cancellation_during_bootstrap_kills_and_reaps_its_ssh() {
    let stub = Stub::new(r#"echo $$ > "$dir/started"; exec sleep 1000"#);
    let fifo = stub.root().join("started");
    nix::unistd::mkfifo(&fifo, nix::sys::stat::Mode::S_IRWXU).unwrap();
    let started = Watched::new(None);
    {
        let started = started.clone();
        // Blocks until the bootstrap stub opens the pipe; a failed test leaves it blocked.
        std::thread::spawn(move || {
            let pid = std::fs::read_to_string(fifo).unwrap();
            *started.lock() = Some(Pid::from_raw(pid.trim().parse().unwrap()));
        });
    }
    let cancelled = Arc::new(AtomicBool::new(false));
    let finished = Watched::new(None);
    let preparing = {
        let finished = finished.clone();
        let cancelled = cancelled.clone();
        let sockets = stub.sockets();
        let env = stub.env.clone();
        std::thread::spawn(move || {
            let result = prepare_remote(
                &sockets,
                HOST,
                RemoteTarget::Create("work".into()),
                None,
                &env,
                later(),
                &cancelled,
            );
            *finished.lock() = Some(result.map(|prepared| format!("{prepared:?}")));
        })
    };
    let pid = started.wait_until("the bootstrap ssh to start", default_timeout(), |pid| *pid);
    assert_eq!(
        waitpid(pid, Some(WaitPidFlag::WNOHANG)),
        Ok(nix::sys::wait::WaitStatus::StillAlive)
    );
    cancelled.store(true, Ordering::Release);
    finished.wait_until(
        "the cancelled preparation to return",
        default_timeout(),
        |result| result.as_ref().map(|_| ()),
    );
    preparing.join().unwrap();
    let error = finished.lock().take().unwrap().unwrap_err();
    assert!(
        format!("{error:#}").contains("Interrupted while starting up"),
        "{error:#}"
    );
    assert_eq!(waitpid(pid, Some(WaitPidFlag::WNOHANG)), Err(Errno::ECHILD));
    assert_eq!(stub.forward_pid(), None);
    assert!(stub.client_sockets().is_empty());
}

#[test]
fn the_caller_deadline_bounds_forward_readiness() {
    // Well inside the forward's own 15 s readiness limit, so only the caller's deadline ends it.
    const DEADLINE: Duration = Duration::from_secs(4);
    let stub = Stub::new(r#"cat "$dir/endpoint.json"; exit 0"#);
    stub.endpoint("work");
    let idle = AtomicBool::new(false);
    let started = Instant::now();
    let error = stub
        .prepare(
            RemoteTarget::Attach("work".into()),
            started + DEADLINE,
            &idle,
        )
        .unwrap_err();
    let elapsed = started.elapsed();
    assert!(
        format!("{error:#}").contains("timed out waiting for the ssh forward to host to come up"),
        "{error:#}"
    );
    assert!(elapsed < Duration::from_secs(12), "{elapsed:?}");
    // Only the session's forward compresses.
    let calls = stub.calls();
    let [bootstrap, forward] = &calls[..] else {
        panic!("one bootstrap and one forward: {calls:?}");
    };
    assert!(bootstrap.contains("'yinz' 'remote-session' "), "{calls:?}");
    assert!(!bootstrap.contains("Compression"), "{calls:?}");
    assert!(forward.contains(" -L "), "{calls:?}");
    assert!(forward.contains(" -o Compression=yes "), "{calls:?}");
    let pid = stub.forward_pid().expect("the forward stage started");
    assert_eq!(waitpid(pid, Some(WaitPidFlag::WNOHANG)), Err(Errno::ECHILD));
    assert!(stub.client_sockets().is_empty());
}
