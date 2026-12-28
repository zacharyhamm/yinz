//! Native remote preparation over real SSH: `prepare_remote` reaches sessions through the
//! fixture's `yinz-remote-pane` ssh_config alias, and `run_prepared` holds each forward for its
//! attachment alone. Run with:
//! cargo x remote-test --build
//! cargo x remote-test --test -- --exact tests::native_remote_prepare_ssh::sequential_ssh::<name>
//!
//! The Docker fixture is one far machine for every checkout on this host. These tests remove
//! only the uniquely named sessions they create, and assume no concurrent remote-test run from
//! another worktree; the discovery case fails with a named precondition when one is visible.
//!
//! The `sequential_ssh` module name routes the tests to the root binary's remote suite.

/// Whether a headless consumer failed because its forward was killed. It reads the end of the
/// stream, unless it still had a frame to acknowledge: that write fails first and is reported.
fn lost_connection(error: &anyhow::Error) -> bool {
    let text = format!("{error:#}");
    let failed_write = text.contains("send native client message")
        && error.downcast_ref::<std::io::Error>().is_some_and(|error| {
            matches!(
                error.kind(),
                std::io::ErrorKind::BrokenPipe | std::io::ErrorKind::ConnectionReset
            )
        });
    failed_write || text.contains("closed the IPC stream before Exit")
}

#[test]
fn a_killed_forward_can_surface_during_a_frame_acknowledgment() {
    use std::io::{Error, ErrorKind};
    let from_write =
        |kind| anyhow::Error::new(Error::from(kind)).context("send native client message");
    for kind in [ErrorKind::BrokenPipe, ErrorKind::ConnectionReset] {
        assert!(lost_connection(&from_write(kind)));
        assert!(!lost_connection(
            &anyhow::Error::new(Error::from(kind)).context("other channel")
        ));
    }
    assert!(lost_connection(&anyhow::anyhow!(
        "closed the IPC stream before Exit"
    )));
    assert!(!lost_connection(&from_write(ErrorKind::TimedOut)));
}

pub(super) mod sequential_ssh {
    use super::lost_connection;
    use nix::{
        errno::Errno,
        sys::wait::{waitpid, WaitPidFlag, WaitStatus},
        unistd::Pid,
    };
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use std::thread::JoinHandle;
    use std::time::{Duration, Instant};
    use yinz_client::remote_failure::{BootstrapCategory, BootstrapError};
    use yinz_client::remote_sessions::{self, PreparedRemote, RemoteTarget};
    use yinz_native_terminal::emulation::terminal::TerminalState;

    const HOST: &str = "yinz-remote-pane";
    const TIMEOUT: Duration = Duration::from_secs(120);
    const PRECONDITION: &str =
        "the remote-test fixture is shared by every worktree on this machine; \
         these tests need no concurrent remote-test run and no leftover running sessions";
    #[test]
    fn routes_to_the_sequential_remote_suite() {
        let module = module_path!();
        assert!(module.ends_with("::sequential_ssh"), "{module}");
        // `cargo x remote-test --test` sends tests whose path contains this marker to
        // `-p yinz --bin yinz`, where the module path drops the crate name.
        let (_, path) = module.split_once("::").unwrap();
        assert_eq!(path, "tests::native_remote_prepare_ssh::sequential_ssh");
    }

    fn shim() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/remote-test/bin/ssh")
    }

    fn quote(text: &str) -> String {
        format!("'{}'", text.replace('\'', "'\\''"))
    }

    /// Run `script` on the far machine through the fixture's ssh.
    fn far_output(script: &str, stdin: Option<&str>) -> std::process::Output {
        use std::io::Write;
        use std::process::{Command, Stdio};
        let mut child = Command::new(shim())
            .args([HOST, script])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut input = child.stdin.take().unwrap();
        if let Some(stdin) = stdin {
            input.write_all(stdin.as_bytes()).unwrap();
        }
        drop(input);
        child.wait_with_output().unwrap()
    }

    fn far(script: &str, stdin: Option<&str>) {
        let output = far_output(script, stdin);
        assert!(output.status.success(), "{script}: {output:?}");
    }

    fn unique(prefix: &str) -> String {
        format!(
            "{prefix}-{}",
            &uuid::Uuid::new_v4().simple().to_string()[..10]
        )
    }

    /// Far sessions and files this test made, removed on success and on panic alike.
    struct Far {
        sessions: Mutex<Vec<String>>,
        root: String,
    }

    impl Far {
        fn new() -> Self {
            let root = format!("/tmp/{}", unique("ynrp"));
            far(&format!("mkdir -p {root}"), None);
            Self {
                sessions: Mutex::new(Vec::new()),
                root,
            }
        }

        fn own(&self, name: &str) {
            self.sessions.lock().unwrap().push(name.to_owned());
        }

        /// Start `name` in the background, running `script` in its only pane.
        fn create(&self, name: &str, script: &str) {
            self.own(name);
            let path = format!("{}/{name}.sh", self.root);
            far(&format!("cat > {path}"), Some(script));
            let layout = format!("layout {{ pane command=\"sh\" {{ args \"{path}\"; }}; }}");
            far(
                &format!(
                    "yinz --layout-string {} attach --create-background {name}",
                    quote(&layout)
                ),
                None,
            );
        }
    }

    impl Drop for Far {
        fn drop(&mut self) {
            let sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
            let mut script = format!("rm -rf {}", self.root);
            for name in sessions.iter() {
                script.push_str(&format!("; yinz kill-session {name} >/dev/null 2>&1"));
            }
            let _ = far_output(&format!("{script}; true"), None);
        }
    }

    /// How the wrapper `ssh` treats the next forward (`-L`) it starts.
    #[derive(Clone, Copy)]
    enum Forward {
        Pass,
        Hang,
        Exit,
        /// Point the forward at a remote socket that does not exist.
        Unreachable,
    }

    /// A wrapper `ssh` in front of the fixture's shim that records every forward's pid (the
    /// shim and ssh exec in place, so it is the forward's own process), and a private client
    /// tunnel directory.
    struct Local {
        dir: tempfile::TempDir,
    }

    impl Local {
        fn new() -> Self {
            assert!(
                shim().exists(),
                "no ssh shim; run 'cargo x remote-test --build' first"
            );
            let dir = tempfile::tempdir().unwrap();
            yinz_test_support::write_warm_script(
                &dir.path().join("ssh"),
                &format!(
                    r#"case " $* " in
  *" -L "*)
    echo $$ >> "$YINZ_TEST_FORWARDS"
    case "$YINZ_TEST_FORWARD_MODE" in
      hang) exec sleep 1000 ;;
      exit) echo "wrapper refused the forward" >&2; exit 255 ;;
      unreachable)
        prev=
        for arg do
          shift
          if [ "$prev" = -L ]; then next="${{arg%%:*}}:/tmp/yinz-prepare-missing.sock"; else next=$arg; fi
          prev=$arg
          set -- "$@" "$next"
        done ;;
    esac ;;
esac
exec {shim} "$@""#,
                    shim = quote(shim().to_str().unwrap()),
                ),
            );
            Self { dir }
        }

        fn root(&self) -> PathBuf {
            self.dir.path().canonicalize().unwrap()
        }

        fn env(&self, mode: Forward) -> yinz_types::envs::EnvironmentVariables {
            let mode = match mode {
                Forward::Pass => "pass",
                Forward::Hang => "hang",
                Forward::Exit => "exit",
                Forward::Unreachable => "unreachable",
            };
            let path = format!(
                "{}:{}:{}",
                self.root().display(),
                shim().parent().unwrap().display(),
                std::env::var("PATH").unwrap()
            );
            yinz_types::envs::EnvironmentVariables::from_data(
                [
                    ("PATH".into(), path),
                    (
                        "YINZ_TEST_FORWARDS".into(),
                        self.root().join("forwards").to_str().unwrap().into(),
                    ),
                    ("YINZ_TEST_FORWARD_MODE".into(), mode.into()),
                ]
                .into(),
            )
        }

        fn sockets(&self) -> PathBuf {
            self.root().join("sessions")
        }

        fn prepare(
            &self,
            target: RemoteTarget,
            mode: Forward,
            deadline: Instant,
            cancelled: &AtomicBool,
        ) -> anyhow::Result<PreparedRemote> {
            remote_sessions::prepare_remote(
                &self.sockets(),
                HOST,
                target,
                None,
                &self.env(mode),
                deadline,
                cancelled,
            )
        }

        fn attach(&self, target: RemoteTarget) -> PreparedRemote {
            self.prepare(
                target,
                Forward::Pass,
                Instant::now() + TIMEOUT,
                &AtomicBool::new(false),
            )
            .unwrap()
        }

        fn forwards(&self) -> Vec<Pid> {
            std::fs::read_to_string(self.root().join("forwards"))
                .unwrap_or_default()
                .lines()
                .map(|pid| Pid::from_raw(pid.parse().unwrap()))
                .collect()
        }

        fn last_forward(&self) -> Pid {
            *self.forwards().last().expect("a forward started")
        }

        /// Forward sockets still in the private client tunnel directory.
        fn client_sockets(&self) -> Vec<PathBuf> {
            std::fs::read_dir(self.root().join("client"))
                .map(|entries| entries.map(|entry| entry.unwrap().path()).collect())
                .unwrap_or_default()
        }

        /// Every forward this test started has been killed and reaped, with its socket removed.
        fn released(&self) {
            for pid in self.forwards() {
                assert!(reaped(pid), "forward {pid} survived");
            }
            assert_eq!(self.client_sockets(), Vec::<PathBuf>::new());
        }

        fn running(&self) -> Vec<String> {
            remote_sessions::discover(HOST, &AtomicBool::new(false), &self.env(Forward::Pass))
                .unwrap()
                .into_iter()
                .filter(|row| row.listing == yinz_cli::sessions::SessionListing::Running)
                .map(|row| row.label)
                .collect()
        }

        fn listed(&self, name: &str) -> bool {
            remote_sessions::discover(HOST, &AtomicBool::new(false), &self.env(Forward::Pass))
                .unwrap()
                .iter()
                .any(|row| row.label == format!("{HOST} / {name}"))
        }
    }

    fn alive(pid: Pid) -> bool {
        waitpid(pid, Some(WaitPidFlag::WNOHANG)) == Ok(WaitStatus::StillAlive)
    }

    fn reaped(pid: Pid) -> bool {
        waitpid(pid, Some(WaitPidFlag::WNOHANG)) == Err(Errno::ECHILD)
    }

    fn category(error: &anyhow::Error) -> Option<BootstrapCategory> {
        error
            .downcast_ref::<BootstrapError>()
            .map(|error| error.category)
    }

    /// A headless `run_prepared` consumer recording to its own capture.
    struct Consumer {
        handle: Option<JoinHandle<anyhow::Result<()>>>,
        capture: PathBuf,
        replay: Replay,
        _dir: tempfile::TempDir,
    }

    impl Consumer {
        fn start(prepared: PreparedRemote, duration_secs: Option<u64>) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let capture = dir.path().join("frames");
            let args = yinz_cli::args::TerminalArgs {
                headless: true,
                record: Some(capture.clone()),
                duration_secs,
                ..Default::default()
            };
            let size = args.opening_size();
            let opts = yinz_cli::args::CliArgs {
                config: Some("/missing/local-config".into()),
                ..Default::default()
            };
            let handle = std::thread::spawn(move || {
                yinz_native_terminal::run_prepared(
                    Arc::new(yinz_runtime::RuntimePaths::from_process().unwrap()),
                    args,
                    opts,
                    prepared,
                    &Default::default(),
                )
            });
            Self {
                handle: Some(handle),
                capture,
                replay: Replay {
                    state: TerminalState::new(size.rows, size.cols),
                    applied: 0,
                    frames: 0,
                },
                _dir: dir,
            }
        }

        fn running(&self) -> bool {
            self.handle
                .as_ref()
                .is_some_and(|handle| !handle.is_finished())
        }

        /// Wait, while the consumer is still attached, until its recording satisfies `done`.
        fn wait_for(&mut self, what: &str, done: impl Fn(&Replay) -> bool) {
            let deadline = Instant::now() + TIMEOUT;
            loop {
                self.replay.read(&self.capture);
                if done(&self.replay) {
                    return;
                }
                if !self.running() {
                    let result = self.handle.take().map(|handle| handle.join().unwrap());
                    panic!("the consumer ended before {what}: {result:?}");
                }
                assert!(Instant::now() < deadline, "timed out waiting for {what}");
                std::thread::park_timeout(Duration::from_millis(50));
            }
        }

        fn first_repaint(&mut self) {
            self.wait_for("the first repaint", |replay| replay.frames > 0);
        }

        fn shows(&mut self, marker: &str) {
            self.wait_for(marker, |replay| replay.shows(marker));
        }

        fn finish(mut self) -> anyhow::Result<()> {
            let handle = self.handle.take().unwrap();
            let deadline = Instant::now() + TIMEOUT;
            while !handle.is_finished() {
                assert!(Instant::now() < deadline, "the consumer never finished");
                std::thread::park_timeout(Duration::from_millis(50));
            }
            handle.join().unwrap()
        }
    }

    /// Frames of a growing recording, replayed as `--record` captures are.
    struct Replay {
        state: TerminalState,
        applied: usize,
        frames: usize,
    }

    impl Replay {
        fn read(&mut self, path: &Path) {
            let Ok(bytes) = std::fs::read(path) else {
                return;
            };
            let mut rest = &bytes[self.applied..];
            while let Some(length) = rest.get(..4) {
                let length = u32::from_le_bytes(length.try_into().unwrap()) as usize;
                let Some(frame) = rest.get(4..4 + length) else {
                    break;
                };
                self.state.apply_frame(frame).unwrap();
                self.frames += 1;
                rest = &rest[4 + length..];
            }
            self.applied = bytes.len() - rest.len();
        }

        fn shows(&self, marker: &str) -> bool {
            let size = self.state.size();
            (0..size.rows).any(|r| {
                (0..size.cols)
                    .map(|c| self.state.screen().cell(r, c).character())
                    .collect::<String>()
                    .contains(marker)
            })
        }
    }

    const IDLE: &str = "echo READY; exec sleep 100000\n";

    #[test]
    #[ignore = "requires the Docker SSH fixture"]
    fn discovers_the_only_session_through_the_alias_and_holds_the_forward_until_detach() {
        let local = Local::new();
        let running = local.running();
        assert!(
            running.is_empty(),
            "unexpected running far sessions {running:?}: {PRECONDITION}"
        );
        let remote = Far::new();
        let name = unique("nrp-discover");
        remote.create(&name, IDLE);
        let prepared = match local.prepare(
            RemoteTarget::Discover,
            Forward::Pass,
            Instant::now() + TIMEOUT,
            &AtomicBool::new(false),
        ) {
            Ok(prepared) => prepared,
            Err(error) if error.to_string().contains("Specify a session name") => panic!(
                "another session appeared during discovery ({:?}): {PRECONDITION}",
                local.running()
            ),
            Err(error) => panic!("{error:#}"),
        };
        assert_eq!(prepared.host(), HOST);
        assert_eq!(prepared.session().as_str(), name);
        let socket = prepared.socket().to_owned();
        let pid = local.last_forward();
        let mut consumer = Consumer::start(prepared, None);
        consumer.first_repaint();
        assert!(alive(pid), "the forward died during the attachment");
        remote_sessions::probe(&socket).unwrap();
        assert!(consumer.running());
        far(&format!("yinz kill-session {name}"), None);
        consumer.finish().unwrap();
        assert!(reaped(pid), "the forward outlived its detached attachment");
        assert!(!socket.exists());
        local.released();
    }

    #[test]
    #[ignore = "requires the Docker SSH fixture"]
    fn attach_and_explicit_create() {
        let local = Local::new();
        let remote = Far::new();
        let name = unique("nrp-create");
        remote.own(&name);
        let missing = local
            .prepare(
                RemoteTarget::Attach(name.clone()),
                Forward::Pass,
                Instant::now() + TIMEOUT,
                &AtomicBool::new(false),
            )
            .unwrap_err();
        assert_eq!(
            category(&missing),
            Some(BootstrapCategory::SessionMissing),
            "{missing:#}"
        );
        assert_eq!(local.forwards(), Vec::new());
        assert_eq!(local.client_sockets(), Vec::<PathBuf>::new());

        let created = local.attach(RemoteTarget::Create(name.clone()));
        assert_eq!(created.session().as_str(), name);
        let pid = local.last_forward();
        assert!(alive(pid));
        drop(created);
        assert!(reaped(pid));

        let attached = local.attach(RemoteTarget::Attach(name.clone()));
        assert_eq!(attached.session().as_str(), name);
        remote_sessions::probe(attached.socket()).unwrap();
        drop(attached);

        let generated = local.attach(RemoteTarget::New(None));
        remote.own(generated.session().as_str());
        remote_sessions::validate_name(generated.session().as_str()).unwrap();
        assert_ne!(generated.session().as_str(), name);
        drop(generated);

        let taken = local
            .prepare(
                RemoteTarget::New(Some(name.clone())),
                Forward::Pass,
                Instant::now() + TIMEOUT,
                &AtomicBool::new(false),
            )
            .unwrap_err();
        assert_eq!(
            category(&taken),
            Some(BootstrapCategory::SessionExists),
            "{taken:#}"
        );
        local.released();
    }

    #[test]
    #[ignore = "requires the Docker SSH fixture"]
    fn two_prepared_attachments_release_independently() {
        let local = Local::new();
        let remote = Far::new();
        let a = unique("nrp-a");
        let b = unique("nrp-b");
        remote.create(&a, IDLE);
        let root = &remote.root;
        remote.create(
            &b,
            &format!(
                "echo B-READY\ni=1\nwhile :; do\n  if [ -e {root}/trigger-$i ]; then echo B-MARK-$i; i=$((i+1)); fi\n  sleep 0.1\ndone\n"
            ),
        );
        let prepared_b = local.attach(RemoteTarget::Attach(b.clone()));
        let socket_b = prepared_b.socket().to_owned();
        let pid_b = local.last_forward();
        let mut consumer_b = Consumer::start(prepared_b, None);
        consumer_b.shows("B-READY");
        let b_still_attached = |consumer: &mut Consumer, trigger: usize| {
            assert!(consumer.running(), "B detached with A");
            assert!(alive(pid_b), "B's forward died with A's");
            remote_sessions::probe(&socket_b).unwrap();
            far(&format!("touch {root}/trigger-{trigger}"), None);
            consumer.shows(&format!("B-MARK-{trigger}"));
        };

        // A detaches client-side, past the opening handshake's limit, while B stays attached.
        let prepared_a = local.attach(RemoteTarget::Attach(a.clone()));
        let socket_a = prepared_a.socket().to_owned();
        let pid_a = local.last_forward();
        Consumer::start(prepared_a, Some(20)).finish().unwrap();
        assert!(reaped(pid_a), "A's forward outlived its detach");
        assert!(!socket_a.exists());
        assert!(
            local.listed(&a),
            "releasing A's forward ended A on the far host"
        );
        b_still_attached(&mut consumer_b, 1);

        // A's transport fails mid-attachment while B stays attached.
        let prepared_a = local.attach(RemoteTarget::Attach(a.clone()));
        let socket_a = prepared_a.socket().to_owned();
        let pid_a = local.last_forward();
        let mut consumer_a = Consumer::start(prepared_a, None);
        consumer_a.first_repaint();
        assert_eq!(
            unsafe { nix::libc::kill(pid_a.as_raw(), nix::libc::SIGKILL) },
            0
        );
        let error = consumer_a.finish().unwrap_err();
        assert!(lost_connection(&error), "{error:#}");
        assert!(reaped(pid_a), "A's failed forward was not reaped");
        assert!(!socket_a.exists());
        b_still_attached(&mut consumer_b, 2);

        // The terminal client's own forward slot is a different owner.
        remote_sessions::set_forward(None);
        remote_sessions::probe(&socket_b).unwrap();
        far(&format!("yinz kill-session {b}"), None);
        consumer_b.finish().unwrap();
        assert!(reaped(pid_b));
        assert!(!socket_b.exists());
        local.released();
    }

    #[test]
    #[ignore = "requires the Docker SSH fixture"]
    fn deadline_cancellation_and_partial_failures_release_local_resources() {
        let local = Local::new();
        let remote = Far::new();
        let name = unique("nrp-fail");
        remote.own(&name);
        let create = || RemoteTarget::Create(name.clone());
        let idle = AtomicBool::new(false);
        // Created first, so the deadline case's bootstrap is a quick attachment.
        drop(local.attach(create()));
        local.released();

        // A caller deadline shorter than the forward's own 15 s readiness limit, which starts
        // only after bootstrap, ends a hung forward.
        let before = local.forwards().len();
        let started = Instant::now();
        let error = local
            .prepare(
                RemoteTarget::Attach(name.clone()),
                Forward::Hang,
                started + Duration::from_secs(8),
                &idle,
            )
            .unwrap_err();
        let elapsed = started.elapsed();
        assert_eq!(local.forwards().len(), before + 1, "{error:#}");
        assert!(
            format!("{error:#}").contains("timed out waiting for the ssh forward"),
            "{error:#}"
        );
        assert!(elapsed < Duration::from_secs(13), "{elapsed:?}");
        local.released();

        // Cancellation while the forward is coming up.
        let cancelled = Arc::new(AtomicBool::new(false));
        let before = local.forwards().len();
        let preparing = {
            let cancelled = cancelled.clone();
            let sockets = local.sockets();
            let env = local.env(Forward::Hang);
            let target = create();
            std::thread::spawn(move || {
                remote_sessions::prepare_remote(
                    &sockets,
                    HOST,
                    target,
                    None,
                    &env,
                    Instant::now() + TIMEOUT,
                    &cancelled,
                )
            })
        };
        let deadline = Instant::now() + TIMEOUT;
        while local.forwards().len() == before {
            assert!(
                !preparing.is_finished(),
                "preparation ended before its forward"
            );
            assert!(Instant::now() < deadline, "the forward never started");
            std::thread::park_timeout(Duration::from_millis(50));
        }
        cancelled.store(true, Ordering::Release);
        let error = preparing.join().unwrap().unwrap_err();
        assert!(
            format!("{error:#}").contains("Interrupted while starting up"),
            "{error:#}"
        );
        local.released();

        // The forward's ssh exits before it carries a connection.
        let error = local
            .prepare(create(), Forward::Exit, Instant::now() + TIMEOUT, &idle)
            .unwrap_err();
        assert!(
            format!("{error:#}").contains(&format!("the ssh forward to {HOST} exited")),
            "{error:#}"
        );
        local.released();

        // The forward comes up but the session does not answer through it.
        let error = local
            .prepare(
                create(),
                Forward::Unreachable,
                Instant::now() + TIMEOUT,
                &idle,
            )
            .unwrap_err();
        assert!(
            format!("{error:#}").contains("is unreachable through SSH"),
            "{error:#}"
        );
        local.released();

        // A consumer that fails before attaching still releases the prepared forward.
        let prepared = local.attach(RemoteTarget::Attach(name.clone()));
        let pid = local.last_forward();
        assert!(alive(pid));
        drop(prepared);
        local.released();

        // Release is local: the session the bootstrap created stays on the far host.
        assert!(local.listed(&name));
    }
}
