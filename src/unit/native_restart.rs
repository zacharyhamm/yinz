//! Real-process acceptance of the native in-place update restart (#428, from #257).
//!
//! Every part that ships runs as it ships: the real coordinator and migration in the
//! coordinator worker, real source and replacement servers (this worktree's `yinz`), the
//! production source window, a real `execve` of the published installation, the production
//! leased entry and `open_input` with its running-image check, and the production admission
//! and successor: provisional attachment, promotion, Consume gated on the
//! destination's decision, record consumption and marker reconciliation.
//!
//! The display-free successor is a shim installation: the `native_restart` example ELF
//! (`examples/native_restart/`) is staged as the native window's own installation and as that
//! installation's prepared release, so the coordinator's Publish installs a new inode of the
//! shim and the window really execs it. The shim runs the production window and successor
//! without a surface and forwards participant helpers and version queries to the real `yinz`.
//! The seams are only the surface-free driver, injected exec failures and the test-only
//! ordering points (see docs/native-terminal.md, "Real-process acceptance"). Those points are
//! compiled only with `attachment-test-support` and armed only by the shim.
//!
//! Ordering rule: a case that interrupts, detaches, renames or supersedes after readiness
//! holds the successor at the non-blocking consume deferral and runs the first coordinator to
//! completion. The coordinator returns only once its worker exited successfully, with the
//! journal Complete and the original restarted, so its session update lock is released before
//! the case acts or starts a second `--resume-client` ([`Restart::defer_until_complete`]).
//! The deferred successor's loop stays live and answers the coordinator's Commit request.
//!
//! The Linux desktop cases are in `restart_desktop.rs`.
//!
//! Remote windows: the `native_restart_remote_*` cases attach the source to the same session through
//! a stub `ssh` and a real relay and helper. `sequential_update_ssh_native.rs` has the cases over a
//! real SSH server.
//!
//! Release updates (#258): the mixed-session cases update a terminal client and a native
//! window together on each channel and follow the pane through the windows' `screen` reports
//! and the terminal's output, typing into the successor through the shim's `type:` lines.
//! A stable label for this prerelease build is reconciled by the coordinator worker's
//! test-only `PINNED_BUILD_VERSION` (see `channel_release`).
use super::native::{
    channel_release, run_coordinator, update_journal, wait_for_native, write_receipt,
};
use super::stub_ssh_host::StubHost;
use super::*;
use crate::live_update::journal::{Journal, Phase};
use serde_json::Value;
use std::{
    cell::RefCell,
    collections::BTreeMap,
    io::{BufRead, BufReader},
    process::{ChildStdin, ExitStatus},
};
use yinz_client::update::resume::{
    native_input::{BACKUP_FILE, MARKER_FILE, ORIGINAL_FILE},
    ExecutableIdentity,
};
use yinz_types::session_update::ReleaseChannel;

/// The real `yinz` the shim forwards everything else to.
pub(super) const YINZ_ENV: &str = "YINZ_TEST_NATIVE_RESTART_YINZ";
/// `headless` or `desktop`.
pub(super) const SURFACE_ENV: &str = "YINZ_TEST_NATIVE_RESTART_SURFACE";
/// The armed ordering points: `point@sequence`, comma separated.
pub(super) const HOLDS_ENV: &str = "YINZ_TEST_NATIVE_RESTART_HOLDS";

/// The shim installation, built with the test binary by `cargo x test -p yinz`.
pub(super) fn shim_binary() -> PathBuf {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/debug/examples/native_restart");
    assert!(
        path.is_file(),
        "build the native_restart example ({}): cargo build --example native_restart, or use \
         cargo x test -p yinz",
        path.display()
    );
    path
}

/// One JSON progress line, with when the test received it.
#[derive(Clone, Debug)]
pub(super) struct Event {
    pub value: Value,
    pub at: Instant,
}

impl Event {
    pub(super) fn name(&self) -> &str {
        self.value["event"].as_str().unwrap_or_default()
    }
}

pub(super) type Events = Watched<Vec<Event>>;

/// A shim process, its JSON progress lines and its stderr log. It is killed and reaped on drop.
pub(super) struct Proc {
    name: String,
    child: Child,
    stdin: Option<ChildStdin>,
    pub(super) events: Events,
    reader: Option<std::thread::JoinHandle<()>>,
    log: PathBuf,
}

impl Proc {
    pub(super) fn spawn(name: &str, mut command: Command, log: PathBuf) -> Self {
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(File::create(&log).unwrap());
        let mut child = command
            .spawn()
            .unwrap_or_else(|error| panic!("spawn {name}: {error}"));
        let stdout = child.stdout.take().unwrap();
        let events = Events::new(Vec::new());
        let sink = events.clone();
        let reader = std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                let value = serde_json::from_str(&line)
                    .unwrap_or_else(|_| serde_json::json!({ "event": "text", "line": line }));
                sink.lock().push(Event {
                    value,
                    at: Instant::now(),
                });
            }
        });
        Self {
            name: name.to_owned(),
            stdin: child.stdin.take(),
            child,
            events,
            reader: Some(reader),
            log,
        }
    }

    pub(super) fn pid(&self) -> u32 {
        self.child.id()
    }

    pub(super) fn events(&self) -> Vec<Event> {
        self.events.get()
    }

    /// The events named `name`, in order.
    pub(super) fn named(&self, name: &str) -> Vec<Event> {
        self.events()
            .into_iter()
            .filter(|event| event.name() == name)
            .collect()
    }

    /// Wait for the `n`th (from 0) event named `name` that `accept` takes.
    pub(super) fn nth(&self, name: &str, n: usize, accept: impl Fn(&Value) -> bool) -> Event {
        let what = format!("{} to report {name} #{n}", self.name);
        self.events.wait_until_described(
            &what,
            TIMEOUT,
            |events| {
                events
                    .iter()
                    .filter(|event| event.name() == name && accept(&event.value))
                    .nth(n)
                    .cloned()
            },
            |events| describe_events(events),
        )
    }

    /// Wait for the first event named `name`.
    pub(super) fn event(&self, name: &str) -> Event {
        self.nth(name, 0, |_| true)
    }

    /// Type `text` and a newline into an unheld window through the production typed-text path.
    pub(super) fn type_text(&mut self, text: &str) {
        assert!(!text.contains('\n'), "one line: {text:?}");
        self.input(&format!("type:{text}"));
    }

    /// Enter a field value without appending a line ending.
    pub(super) fn type_field(&mut self, text: &str) {
        assert!(!text.contains('\n'), "one line: {text:?}");
        self.input(&format!("field:{text}"));
    }

    /// Press `key`, such as `enter` or `ctrl p`, in an unheld window through the production key
    /// path. A digit is a bookmark.
    pub(super) fn press(&mut self, key: &str) {
        self.input(&format!("key:{key}"));
    }

    /// Hold `key` until it has repeated this often.
    #[cfg_attr(
        not(target_os = "linux"),
        expect(dead_code, reason = "used only by the Linux app cases")
    )]
    pub(super) fn hold(&mut self, key: &str, repeats: usize) {
        self.input(&format!("hold:{repeats} {key}"));
    }

    /// Write an input line of the shim.
    pub(super) fn input(&mut self, line: &str) {
        let stdin = self.stdin.as_mut().expect("the process has a stdin");
        stdin.write_all(format!("{line}\n").as_bytes()).unwrap();
        stdin.flush().unwrap();
    }

    /// Wait for a `screen` report, after the first event named `after` (or any, for `None`),
    /// whose visible text contains every one of `expected`.
    pub(super) fn screen_showing(&self, after: Option<&str>, expected: &[&str]) -> Event {
        let what = format!(
            "{} to show {expected:?}{}",
            self.name,
            after
                .map(|after| format!(" after {after}"))
                .unwrap_or_default()
        );
        self.events.wait_until_described(
            &what,
            TIMEOUT,
            |events| {
                let start = match after {
                    Some(after) => events.iter().position(|event| event.name() == after)?,
                    None => 0,
                };
                events[start..]
                    .iter()
                    .find(|event| {
                        event.name() == "screen"
                            && event.value["text"].as_str().is_some_and(|text| {
                                expected.iter().all(|expected| text.contains(expected))
                            })
                    })
                    .cloned()
            },
            |events| describe_events(events),
        )
    }

    /// Wait until the window's screen, as it is now, satisfies `accept`. The shim reports every
    /// change, so that is the last report.
    pub(super) fn screen_until(&self, what: &str, accept: impl Fn(&str) -> bool) {
        self.events.wait_until_described(
            &format!("{} to show {what}", self.name),
            TIMEOUT,
            |events| {
                let screen = events.iter().rfind(|event| event.name() == "screen")?;
                accept(screen.value["text"].as_str()?).then_some(())
            },
            |events| describe_events(events),
        )
    }

    /// Write the one byte that releases the current hold.
    pub(super) fn release(&mut self) {
        let stdin = self.stdin.as_mut().expect("the process has a stdin");
        stdin.write_all(b"\n").unwrap();
        stdin.flush().unwrap();
    }

    /// Wait for the process to exit.
    pub(super) fn wait_exit(&mut self) -> ExitStatus {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                return status;
            }
            assert!(
                Instant::now() < deadline,
                "{} did not exit: {}",
                self.name,
                self.describe()
            );
            std::thread::park_timeout(Duration::from_millis(10));
        }
    }

    /// SIGKILL and reap, as a crash would end it.
    #[cfg_attr(
        not(target_os = "linux"),
        expect(dead_code, reason = "used only by the Linux desktop cases")
    )]
    pub(super) fn kill(&mut self) -> ExitStatus {
        let _ = self.child.kill();
        self.child.wait().unwrap()
    }

    pub(super) fn exited(&mut self) -> bool {
        self.child.try_wait().unwrap().is_some()
    }

    fn describe(&self) -> String {
        describe_process(&self.name, &self.events, &self.log)
    }

    fn registration(&self) -> (String, Events, PathBuf) {
        (self.name.clone(), self.events.clone(), self.log.clone())
    }
}

impl Drop for Proc {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        self.stdin.take();
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
        if std::thread::panicking() {
            eprintln!("{}", self.describe());
        }
    }
}

pub(super) fn describe_events(events: &[Event]) -> String {
    events
        .iter()
        .map(|event| event.value.to_string())
        .collect::<Vec<_>>()
        .join("\n")
}

fn describe_process(name: &str, events: &Events, log: &Path) -> String {
    let stderr = fs::read(log).unwrap_or_default();
    let tail = String::from_utf8_lossy(&stderr[stderr.len().saturating_sub(8 * 1024)..]);
    format!(
        "{name} events:\n{}\n{name} stderr tail:\n{tail}",
        describe_events(&events.lock())
    )
}

/// The native window's own installation: the shim, its data directory and its prepared
/// release, apart from the server's `yinz` installation.
pub(super) struct ShimInstall {
    /// The canonical installed executable, which Publish replaces.
    pub executable: PathBuf,
    /// `XDG_DATA_HOME` of every shim process, so source and successor share the default data
    /// directory, as a reopened window does.
    pub xdg: PathBuf,
    /// The default data directory that a shim process resolves.
    data: PathBuf,
}

/// The data directory that a process with this `XDG_DATA_HOME` and the HOME of the fixture at `root`
/// uses unless it is given one. macOS has no `XDG_DATA_HOME`, so there HOME decides.
pub(super) fn default_data(root: &Path, xdg: &Path) -> PathBuf {
    if cfg!(target_os = "macos") {
        root.join("home/Library/Application Support/org.Yinz-Contributors.Yinz")
    } else {
        xdg.join("yinz")
    }
}

impl ShimInstall {
    /// Install the shim with its own data directory and nothing prepared, as a source update
    /// finds it: the coordinator must stream the source artifact to it and prepare it (#259).
    pub(super) fn install(fixture: &Fixture) -> Self {
        let directory = fixture.executables().join("window");
        fs::create_dir(&directory).unwrap();
        let executable = directory.join("yinz");
        yinz_test_support::copy_executable(&shim_binary(), &executable);
        let xdg = fixture.root.path().join("window-xdg");
        // The processes of the server's installation name their own with `--data-dir`.
        let data = default_data(fixture.root.path(), &xdg);
        yinz_runtime::builtin_generation::install(&data).unwrap();
        Self {
            executable: executable.canonicalize().unwrap(),
            xdg,
            data,
        }
    }

    /// The window's data directory.
    pub(super) fn data(&self) -> PathBuf {
        self.data.clone()
    }

    /// Install the shim and prepare `release_image` as its release for `operation`.
    pub(super) fn stage(
        fixture: &Fixture,
        operation: &str,
        release: &crate::update::Release,
        release_image: &Path,
    ) -> Self {
        let install = Self::install(fixture);
        install.prepare(fixture, operation, release, release_image);
        install
    }

    /// Where the window's release for `operation` is prepared.
    fn prepared(fixture: &Fixture, operation: &str) -> PathBuf {
        fixture
            .executables()
            .join(format!("window-release-{operation}"))
    }

    /// Prepare `release_image` as this installation's release for `operation`.
    fn prepare(
        &self,
        fixture: &Fixture,
        operation: &str,
        release: &crate::update::Release,
        release_image: &Path,
    ) {
        let data = self.data();
        let prepared = Self::prepared(fixture, operation);
        fs::create_dir(&prepared).unwrap();
        yinz_test_support::copy_executable(release_image, &prepared.join("yinz"));
        yinz_runtime::builtin_generation::install(&prepared).unwrap();
        // Drop process locks while retaining the durable prepared installation.
        drop(Transaction::prepare(&prepared, &self.executable, &data, operation).unwrap());
        write_receipt(&data, &self.executable, operation, release);
    }
}

/// How the installations are readied for the update.
pub(super) enum Stage<'a> {
    /// A release update: the server installation and the window's shim installation are
    /// prepared, the window's with this image (#428).
    Release(&'a Path),
    /// A source update from the stripped, marked real `yinz` (`source_fixture_release`). Nothing
    /// is prepared: the coordinator transfers the artifact to the window's own installation and
    /// prepares and publishes both, so the window execs the real `yinz` (#259). Only a desktop
    /// surface can run that successor.
    #[cfg_attr(
        not(target_os = "linux"),
        expect(dead_code, reason = "only the Linux desktop tests start one")
    )]
    Source,
}

/// One update of a session with an ordinary terminal client and a native shim window.
pub(super) struct Restart {
    pub(super) fixture: Fixture,
    pub(super) operation: String,
    pub(super) window: ShimInstall,
    /// The release the coordinator installs.
    pub(super) release: crate::update::Release,
    /// The source window's original client.
    pub(super) native: ClientId,
    pub(super) source: Proc,
    /// The channel the update installs on.
    pub(super) channel: ReleaseChannel,
    surface: &'static str,
    processes: RefCell<Vec<(String, Events, PathBuf)>>,
    spawned: std::cell::Cell<usize>,
    /// The ordinary terminal client, attached to the first tab.
    pub(super) first: Attached,
    /// How the windows reach the session, unless they attach to it directly.
    remote: Option<StubHost>,
}

impl Restart {
    /// Start a session, stage both installations for one operation and attach the source shim
    /// window, whose ordering points are `holds` and whose first `failures` execs fail.
    pub(super) fn start(holds: &str, failures: usize) -> Self {
        Self::start_with(holds, failures, &shim_binary())
    }

    /// As [`Self::start`], with `release_image` as the window installation's release.
    pub(super) fn start_with(holds: &str, failures: usize, release_image: &Path) -> Self {
        Self::start_on(
            "headless",
            ReleaseChannel::Prerelease,
            holds,
            failures,
            Stage::Release(release_image),
            |_| {},
            |_: &mut Command| {},
        )
    }

    /// A headless, unheld update on `channel` (#258).
    pub(super) fn start_release(channel: ReleaseChannel) -> Self {
        Self::start_on(
            "headless",
            channel,
            "",
            0,
            Stage::Release(&shim_binary()),
            |_| {},
            |_: &mut Command| {},
        )
    }

    /// A headless update whose window reaches the session through a QUIC tunnel.
    pub(super) fn start_remote(holds: &str) -> Self {
        Self::start_remote_on("headless", holds, |_: &mut Command| {})
    }

    /// [`Self::start_remote`] on a `surface`, with `environment` as for [`Self::start_on`].
    pub(super) fn start_remote_on(
        surface: &'static str,
        holds: &str,
        environment: impl Fn(&mut Command) + 'static,
    ) -> Self {
        let mut restart = Self::staged(
            surface,
            ReleaseChannel::Prerelease,
            Stage::Release(&shim_binary()),
            |_| {},
            environment,
        );
        restart.remote = Some(StubHost::new(&restart.fixture.command(), "127.0.0.1"));
        restart.attach_source(holds, 0);
        restart
    }

    /// A headless window of a session here or behind a tunnel. `configure` prepares the session, and
    /// everyone but its first terminal reaches it over the line that this returns.
    #[cfg(target_os = "linux")]
    pub(super) fn start_recorded(
        remote: bool,
        configure: impl FnOnce(&Fixture),
    ) -> (Self, super::session_line::SessionLine) {
        let mut restart = Self::staged(
            "headless",
            ReleaseChannel::Prerelease,
            Stage::Release(&shim_binary()),
            configure,
            |_| {},
        );
        if remote {
            restart.remote = Some(StubHost::new(&restart.fixture.command(), "127.0.0.1"));
        }
        let hidden = restart.fixture.root.socket_dir().join("recorded");
        let socket = restart.fixture.socket();
        let line = super::session_line::SessionLine::before(&socket, &hidden);
        restart.attach_source("", 0);
        (restart, line)
    }

    /// Start on a `surface` for an update on `channel`, with `configure` adjusting the fixture
    /// before the session starts and `environment` every shim process's command.
    pub(super) fn start_on(
        surface: &'static str,
        channel: ReleaseChannel,
        holds: &str,
        failures: usize,
        stage: Stage<'_>,
        configure: impl FnOnce(&Fixture),
        environment: impl Fn(&mut Command) + 'static,
    ) -> Self {
        let mut restart = Self::staged(surface, channel, stage, configure, environment);
        restart.attach_source(holds, failures);
        restart
    }

    /// [`Self::start_on`] without the source window.
    fn staged(
        surface: &'static str,
        channel: ReleaseChannel,
        stage: Stage<'_>,
        configure: impl FnOnce(&Fixture),
        environment: impl Fn(&mut Command) + 'static,
    ) -> Self {
        let fixture = Fixture::new();
        // Panes must sit in transferable pty hosts for the session to migrate.
        fs::write(
            fixture.root.path().join("config.kdl"),
            "detachable_panes true\nmirror_session false\nload_plugins clear-defaults=true\n\
             default_mode \"locked\"\n",
        )
        .unwrap();
        configure(&fixture);
        fixture.start();
        let first = Attached::start(&fixture);
        first.wait_for("READY-first");
        let operation = uuid::Uuid::new_v4().to_string();
        // Both installations' receipts pin the release the coordinator is given: Prepare
        // refuses an operation reused with other release metadata.
        let (release, window) = match stage {
            Stage::Release(release_image) => {
                let release = channel_release(channel).release;
                fixture.prepare(&operation);
                write_receipt(&fixture.data, &fixture.binary, &operation, &release);
                let window = ShimInstall::stage(&fixture, &operation, &release, release_image);
                (release, window)
            },
            Stage::Source => {
                assert_eq!(
                    surface, "desktop",
                    "only a window can run the real successor"
                );
                (
                    super::source_fixture_release(&fixture, &operation),
                    ShimInstall::install(&fixture),
                )
            },
        };
        let environment: ShimEnvironment = Box::new(environment);
        ENVIRONMENT.with(|slot| *slot.borrow_mut() = Some(environment));
        Self {
            source: Proc::spawn(
                "placeholder",
                Command::new("/usr/bin/true"),
                fixture.root.path().join("placeholder.log"),
            ),
            fixture,
            operation,
            window,
            release,
            native: ClientId::new(1),
            channel,
            surface,
            processes: RefCell::new(Vec::new()),
            spawned: std::cell::Cell::new(0),
            first,
            remote: None,
        }
    }

    fn attach_source(&mut self, holds: &str, failures: usize) {
        self.source = self.spawn_source("source", holds, failures);
        self.source.event("attached");
        let mut peer = Peer::connect(&self.fixture.socket());
        self.native = wait_for_native(&mut peer, &self.operation, true, |_| true);
    }

    /// Stage another update to the same release after a finished one, for the window whose client
    /// is now `native`.
    fn stage_again(&mut self, native: ClientId) {
        self.operation = uuid::Uuid::new_v4().to_string();
        self.native = native;
        fs::remove_dir_all(self.fixture.release()).unwrap();
        self.fixture.prepare(&self.operation);
        write_receipt(
            &self.fixture.data,
            &self.fixture.binary,
            &self.operation,
            &self.release,
        );
        self.window.prepare(
            &self.fixture,
            &self.operation,
            &self.release,
            &shim_binary(),
        );
    }

    /// A shim command in this fixture's isolated environment with the window's data
    /// directory, the real `yinz` to forward to, and the ordering points `holds`.
    pub(super) fn shim(&self, executable: &Path, holds: &str) -> Command {
        let mut command = self.fixture.isolated_command(executable);
        command
            .env("XDG_DATA_HOME", &self.window.xdg)
            .env(YINZ_ENV, &self.fixture.binary)
            .env(SURFACE_ENV, self.surface)
            .env(HOLDS_ENV, holds);
        if let Some(remote) = &self.remote {
            let path = std::env::var("PATH").unwrap_or_default();
            command.env("PATH", format!("{}:{path}", remote.root().display()));
        }
        ENVIRONMENT.with(|slot| {
            if let Some(environment) = slot.borrow().as_ref() {
                environment(&mut command);
            }
        });
        command
    }

    /// Spawn a process and keep its events for the diagnostics.
    pub(super) fn spawn(&self, name: &str, command: Command) -> Proc {
        let index = self.spawned.get();
        self.spawned.set(index + 1);
        let log = self.fixture.root.path().join(format!("{index}-{name}.log"));
        let process = Proc::spawn(name, command, log);
        self.processes.borrow_mut().push(process.registration());
        process
    }

    /// A production source window from the installed shim.
    pub(super) fn spawn_source(&self, name: &str, holds: &str, failures: usize) -> Proc {
        let mut command = self.shim(&self.window.executable, holds);
        command.args([
            "source",
            "--session",
            SESSION,
            "--fail-execs",
            &failures.to_string(),
        ]);
        if self.remote.is_some() {
            command.args(["--remote", "box", "--transport", "quic"]);
        }
        self.spawn(name, command)
    }

    /// A fresh source window attached as a participant, for a CURRENT, and its client.
    pub(super) fn fresh_window(&self, name: &str, holds: &str) -> (Proc, ClientId) {
        let known = self.clients();
        let window = self.spawn_source(name, holds, 0);
        window.event("attached");
        let mut peer = Peer::connect(&self.fixture.socket());
        let id = wait_for_native(&mut peer, &self.operation, true, |client| {
            !known.contains(&client.id) && client.resumed.is_none()
        });
        (window, id)
    }

    /// Run the coordinator worker: the update, or `--resume-client ORIGINAL --client CURRENT`.
    /// It returns only after the worker exited successfully, so its session update lock is
    /// released.
    pub(super) fn coordinate(&self, resume: Option<(ClientId, ClientId)>, expect_recovery: bool) {
        self.run(resume, expect_recovery, None);
    }

    /// Run `--resume-client` and require that it is refused naming `reason`.
    pub(super) fn refuse_resume(&self, original: ClientId, current: ClientId, reason: &str) {
        self.run(Some((original, current)), false, Some(reason));
    }

    fn run(
        &self,
        resume: Option<(ClientId, ClientId)>,
        expect_recovery: bool,
        recovery_error: Option<&str>,
    ) {
        let path = self.fixture.root.path().join("coordinator.json");
        // A source update reports its own build; a release label may differ from it (#258).
        let build_version = if self.release.source.is_some() {
            None
        } else {
            channel_release(self.channel).build_version
        };
        fs::write(
            &path,
            serde_json::to_vec(&CoordinatorFixture {
                socket: self.fixture.socket(),
                data: self.fixture.data.clone(),
                operation: self.operation.clone(),
                release: self.release.clone(),
                stale_clients: false,
                expect_recovery,
                resume,
                recovery_error: recovery_error.map(str::to_owned),
                build_version,
                refusal: None,
                discover: false,
                client_answer_timeout: None,
            })
            .unwrap(),
        )
        .unwrap();
        run_coordinator(&self.fixture, &path, &|| false, &|log| {
            self.diagnostics(log)
        });
    }

    /// The ordering rule: run the update while the source's successor waits at the consume
    /// deferral, so readiness, commit and Complete finish first. Afterwards the journal is
    /// Complete with the original restarted, the coordinator exited, and the successor is
    /// still deferred, its input claimed.
    pub(super) fn defer_until_complete(&self) {
        self.coordinate(None, false);
        let journal = self.journal();
        assert_eq!(journal.phase, Phase::Complete, "{journal:?}");
        assert!(journal.restarted_clients.contains(&self.native));
        self.source.event("deferred");
        assert!(
            self.source.named("requested").is_empty(),
            "a deferred successor sends no Consume"
        );
    }

    pub(super) fn diagnostics(&self, log: &Path) -> String {
        let mut text = coordinator_diagnostics(&self.fixture, &self.operation, log);
        for (name, events, log) in self.processes.borrow().iter() {
            text.push('\n');
            text.push_str(&describe_process(name, events, log));
        }
        text
    }

    /// Wait until the replacement's inventory satisfies `accept`.
    /// Wait until the replacement's inventory satisfies `accept`. The inventory is server
    /// state with no notification, so it is polled.
    pub(super) fn inventory_until(&self, what: &str, accept: impl Fn(&Inventory) -> bool) {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            let inventory = self.inventory();
            if accept(&inventory) {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for {what}: {inventory:?}"
            );
            std::thread::park_timeout(Duration::from_millis(20));
        }
    }

    pub(super) fn journal(&self) -> Journal {
        update_journal(&self.fixture, &self.operation)
    }

    pub(super) fn inventory(&self) -> Inventory {
        Peer::connect(&self.fixture.socket()).inventory(&self.operation)
    }

    fn clients(&self) -> Vec<ClientId> {
        self.inventory()
            .clients
            .into_iter()
            .map(|client| client.id)
            .collect()
    }

    /// The replacement clients resumed for the original.
    pub(super) fn resumed(&self) -> Vec<ClientId> {
        self.inventory()
            .clients
            .into_iter()
            .filter(|client| {
                client
                    .resumed
                    .as_ref()
                    .is_some_and(|(op, id)| *op == self.operation && *id == self.native)
            })
            .map(|client| client.id)
            .collect()
    }

    /// The replacement's native participant that is not a promoted successor.
    fn reconnected(&self) -> ClientId {
        let mut replacement = Peer::connect(&self.fixture.socket());
        // Its client ID says nothing: each server allocates its own, one for every probe too, so it can
        // be the original's.
        let expected = self.journal().replacement.expect("recorded replacement");
        assert_eq!(
            replacement.inventory(&self.operation).server_instance,
            expected.server_instance
        );
        wait_for_native(&mut replacement, &self.operation, true, |client| {
            client.resumed.is_none()
        })
    }

    /// The journal's bound record for the original.
    pub(super) fn record(&self) -> PathBuf {
        self.journal()
            .native_record(self.native)
            .expect("the journal names the window's record")
    }

    pub(super) fn recoverable(&self, record: &Path) -> bool {
        yinz_client::update::resume::record_recoverable(
            record,
            uuid::Uuid::parse_str(&self.operation).unwrap(),
            self.native,
        )
        .unwrap()
    }
}

/// A case's extra environment for every shim process.
type ShimEnvironment = Box<dyn Fn(&mut Command)>;

thread_local! {
    /// The case's extra shim environment, for the desktop cases' display.
    static ENVIRONMENT: RefCell<Option<ShimEnvironment>> = const { RefCell::new(None) };
}

/// Every entry of a record directory: name, inode and bytes.
pub(super) fn record_entries(record: &Path) -> BTreeMap<String, (u64, Vec<u8>)> {
    let Ok(entries) = fs::read_dir(record.parent().unwrap()) else {
        return BTreeMap::new();
    };
    entries
        .map(|entry| {
            let entry = entry.unwrap();
            let metadata = entry.path().symlink_metadata().unwrap();
            (
                entry.file_name().to_string_lossy().into_owned(),
                (metadata.ino(), fs::read(entry.path()).unwrap_or_default()),
            )
        })
        .collect()
}

pub(super) fn entry_names(record: &Path) -> Vec<String> {
    record_entries(record).into_keys().collect()
}

/// The consumption marker's JSON, if there is one.
pub(super) fn marker(record: &Path) -> Option<Value> {
    fs::read(record.with_file_name(MARKER_FILE))
        .ok()
        .map(|bytes| serde_json::from_slice(&bytes).unwrap())
}

pub(super) fn identity(value: &Value) -> ExecutableIdentity {
    serde_json::from_value(value.clone()).unwrap()
}

/// The identity of the image a live process runs, as the kernel reports it.
#[cfg(target_os = "linux")]
pub(super) fn running_image(pid: u32) -> ExecutableIdentity {
    ExecutableIdentity::of_path(Path::new(&format!("/proc/{pid}/exe"))).unwrap()
}

/// The grant's generation and attempt, from a launch line.
pub(super) fn grant_of(launch: &Event) -> (u64, String) {
    let claim = &launch.value["grant"]["claim"];
    (
        claim["generation"].as_u64().unwrap(),
        claim["attempt"].as_str().unwrap().to_owned(),
    )
}

/// A1: the window really execs the published shim, whose successor promotes with the original
/// client's identity, consumes under the destination's decision and retires the record. A later
/// `--resume-client` for that original is a no-op. The running image is the pinned forward
/// image (A8, first part).
#[test]
fn native_restart_replaces_the_window_through_a_real_exec() {
    let restart = Restart::start("", 0);
    restart.coordinate(None, false);
    let source = &restart.source;
    let launch = source.event("launch");
    assert_eq!(launch.value["failed"], false);
    let forward = identity(&launch.value["executable"]);
    assert_eq!(
        forward,
        ExecutableIdentity::of_path(&restart.window.executable).unwrap(),
        "the window pins the published installation"
    );
    let entered = source.event("entered");
    assert_eq!(
        entered.value["pid"], launch.value["pid"],
        "the successor runs in the source's process: a real execve"
    );
    assert_eq!(identity(&entered.value["running"]), forward);
    #[cfg(target_os = "linux")]
    assert_eq!(
        running_image(source.pid()),
        forward,
        "the kernel runs the pinned forward image"
    );
    source.event("promoted");
    let decision = source.nth("decision", 0, |value| value["transition"] == "Consume");
    assert_eq!(decision.value["refusal"], Value::Null);
    source.event("consumed");
    let retired = source.event("retired");
    assert_eq!(retired.value["complete"], true);
    let record = PathBuf::from(launch.value["record"].as_str().unwrap());
    assert!(!record.parent().unwrap().exists(), "the record was retired");

    let journal = restart.journal();
    assert_eq!(journal.phase, Phase::Complete, "{journal:?}");
    assert!(journal.restarted_clients.contains(&restart.native));
    assert!(journal.restart_required.is_empty(), "{journal:?}");
    let resumed = restart.resumed();
    assert_eq!(
        resumed.len(),
        1,
        "the successor attached with the original client's identity"
    );
    // The production promotion advertises the participant revision and source-update support,
    // and the server reports both (#259).
    let successor = restart
        .inventory()
        .clients
        .into_iter()
        .find(|client| client.id == resumed[0])
        .unwrap();
    assert!(
        successor.native_update && successor.supports_update && successor.supports_source_update,
        "{successor:?}"
    );

    // Once retired, a recovery reports success without a launch.
    let launches = source.named("launch").len();
    restart.coordinate(Some((restart.native, restart.native)), false);
    assert_eq!(source.named("launch").len(), launches);
    assert_eq!(restart.journal().phase, Phase::Complete);
}

impl Restart {
    pub(super) fn is_remote(&self) -> bool {
        self.remote.is_some()
    }

    /// The tunnel helpers of this computer that run now.
    pub(super) fn helpers(&self) -> Vec<nix::unistd::Pid> {
        StubHost::local_ends(&self.fixture.root.socket_dir().join("client"))
    }

    /// The window's one tunnel helper. Nothing else may serve it, such as an `ssh -L`.
    pub(super) fn helper(&self) -> nix::unistd::Pid {
        let ends = self.helpers();
        assert_eq!(ends.len(), 1, "the window has one forward: {ends:?}");
        ends[0]
    }

    /// What each `ssh` of the window was for.
    fn ssh_calls(&self) -> Vec<&'static str> {
        self.remote.as_ref().expect("a remote window").kinds()
    }

    /// The one remote native participant that `accept` picks.
    fn remote_participant(
        &self,
        accept: impl Fn(&yinz_types::session_update::Client) -> bool,
    ) -> ClientId {
        let clients = self.inventory().clients;
        let accepted: Vec<_> = clients
            .iter()
            .filter(|client| client.native_update && client.native_remote && accept(client))
            .collect();
        assert_eq!(accepted.len(), 1, "{clients:?}");
        accepted[0].id
    }
}

/// The `ssh` calls of one attachment through a tunnel. A fallback would add a forward.
const TUNNELLED: [&str; 3] = ["bootstrap", "configuration", "relay"];

/// A remote window on a QUIC tunnel restarts in place: its helper ends before the exec, and the
/// successor starts one of its own from the recorded transport and stays a participant, which a
/// second update restarts again.
#[test]
fn native_restart_remote_window_restarts_over_quic() {
    let mut restart = Restart::start_remote("");
    assert_eq!(restart.remote_participant(|_| true), restart.native);
    for update in 0..2 {
        let calls = restart.ssh_calls().len();
        let helper = restart.helper();
        restart.coordinate(None, false);
        let source = &restart.source;
        let entered = source.nth("entered", update, |_| true);
        assert_eq!(entered.value["pid"], source.pid(), "a real execve");
        // An earlier image's child would still be this process's child, dead or alive.
        assert_eq!(entered.value["children"], serde_json::json!([]));
        source.nth("promoted", update, |_| true);
        source.nth("retired", update, |value| value["complete"] == true);
        assert!(source.named("fallback").is_empty());

        assert_ne!(restart.helper(), helper);
        assert_eq!(restart.ssh_calls()[calls..], TUNNELLED);
        let journal = restart.journal();
        assert_eq!(journal.phase, Phase::Complete, "{journal:?}");
        assert!(journal.restarted_clients.contains(&restart.native));
        let resumed = (restart.operation.clone(), restart.native);
        let successor =
            restart.remote_participant(|client| client.resumed.as_ref() == Some(&resumed));
        if update == 0 {
            restart.stage_again(successor);
        }
    }
    restart.source.type_text("THROUGH-THE-NEW-TUNNEL");
    restart
        .source
        .screen_showing(None, &["ECHO-first:THROUGH-THE-NEW-TUNNEL"]);
}

/// The helper ends by SIGTERM, which tells the relay, so the session drops the lost client at once.
/// After a SIGKILL the coordinator would first wait for it.
#[test]
fn native_restart_remote_window_that_loses_its_tunnel_while_held_reconnects() {
    let mut restart = Restart::start_remote("source-held");
    let helper = restart.helper();
    let events = restart.source.events.clone();
    let mut input = restart.source.stdin.take().unwrap();
    std::thread::scope(|scope| {
        let input = &mut input;
        scope.spawn(move || {
            events.wait_until("the held restart", TIMEOUT, |events| {
                events
                    .iter()
                    .any(|event| event.name() == "hold")
                    .then_some(())
            });
            nix::sys::signal::kill(helper, nix::sys::signal::Signal::SIGTERM).unwrap();
            input.write_all(b"\n").unwrap();
        });
        restart.coordinate(None, true);
    });
    let failed = restart.source.event("restart-failed");
    let error = failed.value["error"].as_str().unwrap();
    assert!(error.contains("lost during the native restart"), "{error}");
    assert!(restart.source.named("launch").is_empty());
    let current = restart.reconnected();
    assert_eq!(restart.remote_participant(|_| true), current);
    assert_ne!(restart.helper(), helper);
    assert_eq!(restart.ssh_calls(), [TUNNELLED, TUNNELLED].concat());
}

/// A2: an injected retryable exec failure reconnects the window to the replacement as a
/// participant, the journal keeps the record for RecoveryRequired, and `--resume-client` with
/// that window as CURRENT reuses the record with a newer attempt and grant.
#[test]
fn native_restart_retries_after_an_injected_exec_failure() {
    let restart = Restart::start("", 1);
    restart.coordinate(None, true);
    let source = &restart.source;
    let failed = source.event("launch");
    assert_eq!(failed.value["failed"], true);
    let reason = source.event("restart-failed");
    assert!(
        reason.value["error"]
            .as_str()
            .unwrap()
            .contains("(injected)"),
        "{reason:?}"
    );
    let journal = restart.journal();
    assert_eq!(journal.phase, Phase::RecoveryRequired, "{journal:?}");
    assert!(journal.restart_required.contains(&restart.native));
    let record = restart.record();
    assert_eq!(
        record,
        PathBuf::from(failed.value["record"].as_str().unwrap())
    );
    assert!(record.exists(), "exec-failed keeps the record");
    let current = restart.reconnected();

    restart.coordinate(Some((restart.native, current)), false);
    let retried = source.nth("launch", 1, |_| true);
    assert_eq!(retried.value["failed"], false);
    assert_eq!(retried.value["record"], failed.value["record"]);
    let (first, first_attempt) = grant_of(&failed);
    let (second, second_attempt) = grant_of(&retried);
    assert!(second > first, "a newer grant: {second} after {first}");
    assert_ne!(second_attempt, first_attempt);
    assert_ne!(
        retried.value["entry"], failed.value["entry"],
        "a newer attempt"
    );
    let entered = source.event("entered");
    assert_eq!(entered.value["pid"], retried.value["pid"]);
    assert_eq!(entered.value["sequence"], 2);
    source.event("consumed");
    source.event("retired");
    let journal = restart.journal();
    assert_eq!(journal.phase, Phase::Complete, "{journal:?}");
    assert!(journal.restarted_clients.contains(&restart.native));
    assert!(journal.restart_required.is_empty(), "{journal:?}");
}

/// The server's attempt lifetime (`yinz-server`'s `ATTEMPT_LIFETIME`), counted from grant
/// issuance, which precedes the launch line.
const ATTEMPT_LIFETIME: Duration = Duration::from_secs(30);

/// A3: a successor whose grant expired before it entered is refused by the destination and
/// falls back, before promotion, to an ordinary participant attachment that keeps launcher
/// ownership of the record. `--resume-client` with the fallback window as CURRENT recovers.
#[test]
fn native_restart_falls_back_after_the_attempt_expired() {
    let mut restart = Restart::start("pre-admission@1", 0);
    restart.coordinate(None, true);
    let launch = restart.source.event("launch");
    restart.source.event("hold");
    let journal = restart.journal();
    assert_eq!(journal.phase, Phase::RecoveryRequired, "{journal:?}");
    assert!(journal.restart_required.contains(&restart.native));
    // Timing is the behaviour under test: the grant must outlive its lifetime before the
    // held successor presents it. The lifetime is not configurable (see the module docs).
    let expired = launch.at + ATTEMPT_LIFETIME + Duration::from_secs(1);
    if let Some(left) = expired.checked_duration_since(Instant::now()) {
        std::thread::sleep(left);
    }
    let record = restart.record();
    let before = record_entries(&record);
    restart.source.release();
    let fallback = restart.source.event("fallback");
    assert!(restart.source.named("promoted").is_empty(), "{fallback:?}");
    assert!(record.exists(), "the fallback keeps the record");
    assert!(marker(&record).is_none(), "nothing consumed the record");
    assert_eq!(
        record_entries(&record).get(ORIGINAL_FILE),
        before.get(ORIGINAL_FILE),
        "the original is untouched"
    );
    assert!(restart.resumed().is_empty());
    let current = restart.reconnected();

    restart.coordinate(Some((restart.native, current)), false);
    let entered = restart
        .source
        .nth("entered", 0, |value| value["sequence"] == 2);
    assert_eq!(entered.value["pid"], launch.value["pid"]);
    restart.source.nth("consumed", 0, |_| true);
    restart.source.event("retired");
    assert!(!record.parent().unwrap().exists());
    let journal = restart.journal();
    assert_eq!(journal.phase, Phase::Complete, "{journal:?}");
    assert!(journal.restarted_clients.contains(&restart.native));
    assert!(!restart.source.exited());
}

/// A4: a successor killed after the consumption marker and before the unlink leaves the
/// original, the marker and the backup, recoverable after Complete. A newer attempt from a
/// fresh window finishes the unlink from the existing marker, republished under its attempt,
/// without consuming twice.
#[test]
fn native_restart_recovers_an_interrupted_consume() {
    let mut restart = Restart::start("before-consume@1,interrupt-consume@1", 0);
    restart.defer_until_complete();
    let record = restart.record();
    restart.source.release();
    restart.source.event("interrupted");
    let status = restart.source.wait_exit();
    assert!(!status.success(), "{status:?}");
    let names = entry_names(&record);
    for entry in [ORIGINAL_FILE, MARKER_FILE, BACKUP_FILE] {
        assert!(names.iter().any(|name| name == entry), "{entry}: {names:?}");
    }
    let interrupted = marker(&record).unwrap();
    assert_eq!(interrupted["sequence"], 1);
    assert!(restart.recoverable(&record), "durable and unclaimed");
    let backup = record_entries(&record)[BACKUP_FILE].clone();

    let (mut window, current) = restart.fresh_window("current", "after-consume@2");
    restart.coordinate(Some((restart.native, current)), false);
    window.event("hold");
    let republished = marker(&record).unwrap();
    assert_eq!(
        republished["sequence"], 2,
        "one marker, under the newer attempt"
    );
    assert_eq!(republished["original"], interrupted["original"]);
    let names = entry_names(&record);
    assert!(!names.iter().any(|name| name == ORIGINAL_FILE), "{names:?}");
    assert_eq!(
        record_entries(&record)[BACKUP_FILE],
        backup,
        "the backup is intact until retire"
    );
    assert_eq!(window.named("consumed").len(), 1);
    window.release();
    window.event("retired");
    assert!(!record.parent().unwrap().exists());
    assert_eq!(restart.journal().phase, Phase::Complete);
}

#[cfg(target_os = "linux")]
#[test]
fn native_restart_reuses_consumed_backup_from_fresh_window() {
    use std::os::unix::fs::MetadataExt;
    use yinz_client::update::resume::AttemptWatch;
    let mut restart = Restart::start("before-consume@1,after-consume@1", 0);
    restart.defer_until_complete();
    let original = restart.native;
    let successor = restart.resumed()[0];
    let launch = restart.source.event("launch");
    let pin = identity(&launch.value["executable"]);
    let record = restart.record();
    restart.source.release();
    restart.source.event("consumed");
    restart.source.event("hold");
    assert_eq!(running_image(restart.source.pid()), pin);
    assert!(!record.exists());
    let dir = record.parent().unwrap();
    let entries = || {
        [MARKER_FILE, BACKUP_FILE].map(|name| {
            let path = dir.join(name);
            (fs::metadata(&path).unwrap().ino(), fs::read(path).unwrap())
        })
    };
    let saved = entries();
    let inode = fs::metadata(dir).unwrap().ino();
    let watch = AttemptWatch::open(
        &record,
        uuid::Uuid::parse_str(&restart.operation).unwrap(),
        original,
    )
    .unwrap();
    let first = watch.current().unwrap().unwrap();
    assert_eq!(first.sequence, 1);
    restart.source.kill();
    restart.inventory_until("the held successor to leave", |inv| {
        inv.clients.iter().all(|c| c.id != successor)
    });
    assert_eq!(restart.journal().phase, Phase::Complete);
    assert!(restart.recoverable(&record));
    assert!(restart.source.named("retired").is_empty());
    let (mut window, current) = restart.fresh_window("current", "after-consume");
    restart.coordinate(Some((original, current)), false);
    let retry = window.event("launch");
    assert_eq!(retry.value["record"], launch.value["record"]);
    assert_eq!(restart.record(), record);
    assert!(grant_of(&retry).0 > grant_of(&launch).0);
    assert_ne!(grant_of(&retry).1, grant_of(&launch).1);
    let entered = window.event("entered");
    assert_eq!(entered.value["sequence"], 2);
    assert_eq!(entered.value["pid"], retry.value["pid"]);
    window.event("consumed");
    window.event("hold");
    assert_eq!(running_image(window.pid()), pin);
    assert_eq!(identity(&retry.value["executable"]), pin);
    assert_eq!(window.named("consumed").len(), 1);
    assert_eq!(restart.resumed().len(), 1);
    assert!(!record.exists());
    assert_eq!(fs::metadata(dir).unwrap().ino(), inode);
    assert_eq!(entries(), saved);
    let next = watch.current().unwrap().unwrap();
    assert_eq!(next.sequence, 2);
    assert_ne!(next.fingerprint, first.fingerprint);
    window.release();
    assert_eq!(window.event("retired").value["complete"], true);
    assert!(!dir.exists());
    let journal = restart.journal();
    assert_eq!(journal.phase, Phase::Complete);
    assert!(journal.restarted_clients.contains(&original));
    assert!(!journal.restart_required.contains(&original));
    restart.coordinate(Some((original, original)), false);
    assert_eq!(window.named("launch").len(), 1);
}

/// A4: rerunning a consumed attempt's own entry is refused with the documented
/// already-consumed code and changes nothing.
#[test]
fn native_restart_refuses_a_consumed_attempts_entry() {
    let mut restart = Restart::start("before-consume@1,after-consume@1", 0);
    restart.defer_until_complete();
    let launch = restart.source.event("launch");
    restart.source.release();
    restart.source.event("consumed");
    restart.source.event("hold");
    let record = restart.record();
    let before = record_entries(&record);
    let entry: Vec<String> = serde_json::from_value(launch.value["entry"].clone()).unwrap();
    let mut command = restart.shim(&restart.window.executable, "");
    command.arg("--resume-client").arg(&record).args(&entry);
    let mut rerun = restart.spawn("rerun", command);
    let refused = rerun.event("refused");
    assert_eq!(
        refused.value["code"], "already-consumed-by-attempt",
        "{refused:?}"
    );
    assert!(!rerun.wait_exit().success());
    assert_eq!(record_entries(&record), before, "the record is unchanged");
    restart.source.release();
    restart.source.event("retired");
}

/// A5: a session rename after readiness and Complete revokes the receipt epoch, so the
/// deferred Consume is refused as `retired`. The window stays attached under the new name and
/// keeps the record; `--resume-client` is refused because the session is gone.
#[test]
fn native_restart_consume_is_retired_by_a_rename() {
    let mut restart = Restart::start("before-consume@1", 0);
    restart.defer_until_complete();
    let successor = *restart.resumed().first().expect("readiness was recorded");
    let record = restart.record();
    let renamed = format!("{SESSION}-renamed");
    let status = restart
        .fixture
        .command()
        .args(["--session", SESSION, "action", "rename-session", &renamed])
        .stdin(Stdio::null())
        .status()
        .unwrap();
    assert!(status.success(), "rename the session: {status}");
    assert_retired(&mut restart, &record);
    let socket = restart.fixture.socket().with_file_name(&renamed);
    let inventory = Peer::connect(&socket).inventory(&restart.operation);
    assert!(
        inventory
            .clients
            .iter()
            .any(|client| client.id == successor),
        "the window stays attached under the new name"
    );
    // The replacement no longer serves the recorded session name.
    restart.refuse_resume(
        restart.native,
        successor,
        "the recorded replacement server is unavailable",
    );
}

/// A5: a migration preparation (the coordinator's `PrepareUpdate`, which quiesces the session)
/// after readiness and Complete is refused the same way. Aborting it restores the session.
#[test]
fn native_restart_consume_is_retired_by_a_migration_prepare() {
    let mut restart = Restart::start("before-consume@1", 0);
    restart.defer_until_complete();
    let successor = *restart.resumed().first().expect("readiness was recorded");
    let record = restart.record();
    let migration = uuid::Uuid::new_v4().to_string();
    let mut peer = Peer::connect(&restart.fixture.socket());
    peer.request(&migration, SessionCommand::PrepareUpdate)
        .unwrap();
    assert_retired(&mut restart, &record);
    assert!(
        restart
            .inventory()
            .clients
            .iter()
            .any(|client| client.id == successor),
        "the window stays attached"
    );
    peer.request(&migration, SessionCommand::AbortMigration)
        .unwrap();
}

/// Open the deferred source's gate and require the `retired` refusal, the window still
/// running, and the record kept unconsumed as the docs table says.
fn assert_retired(restart: &mut Restart, record: &Path) {
    restart.source.release();
    let decision = restart.source.event("decision");
    assert_eq!(decision.value["refusal"], "retired", "{decision:?}");
    let relinquished = restart.source.event("relinquished");
    assert_eq!(relinquished.value["why"], "retired");
    assert!(restart.source.named("consumed").is_empty());
    assert!(record.exists(), "a retired successor leaves the record");
    assert!(marker(record).is_none());
}

/// A6: a successor whose client was detached after Complete. The server's detach sends the
/// window `Exit` before it removes the client, so the production window ends its attachment
/// and exits before any decision: it never sends Consume, and the record stays untouched and
/// recoverable (the docs' failure table). A fresh window then recovers with a newer grant.
///
/// The consume gate is never opened: the window exits on its own, so nothing is written to
/// its stdin after the detach.
#[test]
fn native_restart_detached_successor_recovers_with_a_newer_grant() {
    let mut restart = Restart::start("before-consume@1", 0);
    restart.defer_until_complete();
    let successor = *restart.resumed().first().expect("readiness was recorded");
    let launch = restart.source.event("launch");
    let record = restart.record();
    let before = record_entries(&record);
    Peer::connect(&restart.fixture.socket())
        .sender
        .send_client_msg(ClientToServerMsg::DetachSession {
            client_ids: vec![successor],
        })
        .unwrap();
    let outcome = restart.source.events.wait_until_described(
        "the detached successor's outcome",
        TIMEOUT,
        |events| {
            events.iter().find_map(|event| match event.name() {
                "decision" | "relinquished" | "exit" | "stopped" | "refused" => Some(event.clone()),
                _ => None,
            })
        },
        |events| describe_events(events),
    );
    assert_eq!(
        outcome.name(),
        "exit",
        "the detach ends the successor's attachment and process: {outcome:?}"
    );
    let status = restart.source.wait_exit();
    assert!(status.success(), "the successor exits normally: {status}");
    restart.inventory_until("the successor's client to detach", |inventory| {
        !inventory
            .clients
            .iter()
            .any(|client| client.id == successor)
    });
    for never in ["requested", "decision", "consumed", "gate-open"] {
        assert!(
            restart.source.named(never).is_empty(),
            "a detached successor reports no {never}: {}",
            describe_events(&restart.source.events())
        );
    }
    assert_eq!(record_entries(&record), before, "the record is untouched");
    assert!(marker(&record).is_none());
    assert!(restart.recoverable(&record));

    let (window, current) = restart.fresh_window("current", "");
    restart.coordinate(Some((restart.native, current)), false);
    let retried = window.event("launch");
    assert!(grant_of(&retried).0 > grant_of(&launch).0, "a newer grant");
    window.event("consumed");
    window.event("retired");
    assert!(!record.parent().unwrap().exists());
    assert!(restart
        .journal()
        .restarted_clients
        .contains(&restart.native));
}

/// A7: a newer attempt from a second window supersedes a deferred stale holder. The holder's
/// authority poll relinquishes within the newer launch's unclaimed wait, with no test step in
/// between; the newer successor consumes exactly once and the stale holder never consumes.
#[test]
fn native_restart_newer_attempt_supersedes_a_stale_holder() {
    let mut restart = Restart::start("before-consume@1", 0);
    restart.defer_until_complete();
    let stale = *restart.resumed().first().expect("readiness was recorded");
    let record = restart.record();
    let (window, current) = restart.fresh_window("w2", "");
    restart.coordinate(Some((restart.native, current)), false);
    restart.source.event("relinquished");
    window.event("consumed");
    window.event("retired");
    restart.source.release();
    restart.source.events.wait_until_described(
        "the stale holder to report its opened gate",
        TIMEOUT,
        |events| {
            events
                .iter()
                .any(|event| event.name() == "gate-open")
                .then_some(())
        },
        |events| describe_events(events),
    );
    for decision in restart.source.named("decision") {
        assert_eq!(decision.value["refusal"], "superseded", "{decision:?}");
    }
    assert!(restart.source.named("consumed").is_empty());
    assert_eq!(window.named("consumed").len(), 1);
    assert!(!record.parent().unwrap().exists());
    assert!(
        restart.resumed().iter().any(|client| *client != stale),
        "the newer successor resumed the original"
    );
    assert!(restart
        .journal()
        .restarted_clients
        .contains(&restart.native));
}

/// A8: a different-inode copy of the shim run with a kept attempt's entry is refused with the
/// executable binding code (`binding-mismatch` on `Executable`: the running image is not the
/// record's bound forward image) and leaves the record untouched.
#[test]
fn native_restart_refuses_an_entry_from_another_image() {
    let restart = Restart::start("", 1);
    restart.coordinate(None, true);
    let failed = restart.source.event("launch");
    assert_eq!(failed.value["failed"], true);
    restart.source.event("restart-failed");
    let record = restart.record();
    let before = record_entries(&record);
    let copy = restart.fixture.executables().join("other-image");
    yinz_test_support::copy_executable(&restart.window.executable, &copy);
    assert_ne!(
        ExecutableIdentity::of_path(&copy).unwrap(),
        identity(&failed.value["executable"])
    );
    let entry: Vec<String> = serde_json::from_value(failed.value["entry"].clone()).unwrap();
    let mut command = restart.shim(&copy, "");
    command.arg("--resume-client").arg(&record).args(&entry);
    let mut rerun = restart.spawn("other-image", command);
    let refused = rerun.event("refused");
    assert_eq!(refused.value["code"], "binding-mismatch", "{refused:?}");
    assert!(
        refused.value["error"]
            .as_str()
            .unwrap()
            .contains("Executable"),
        "{refused:?}"
    );
    assert!(!rerun.wait_exit().success());
    assert_eq!(record_entries(&record), before, "the record is untouched");
}

/// A8: an image without this build's native support, staged as the release before Publish so
/// the order is fixed, is refused `unsupported-executable` at the window's prepare probe,
/// before any launch.
#[test]
fn native_restart_refuses_an_unsupported_published_image() {
    let scratch = tempfile::tempdir().unwrap();
    let image = scratch.path().join("yinz");
    yinz_test_support::write_warm_script(
        &image,
        &format!(
            "if [ \"$1\" = --native-resume-support ]; then echo unsupported; exit 0; fi\n\
             exec \"${YINZ_ENV}\" \"$@\"\n"
        ),
    );
    let restart = Restart::start_with("", 0, &image);
    restart.coordinate(None, true);
    let failed = restart.source.event("restart-failed");
    assert!(
        failed.value["error"]
            .as_str()
            .unwrap()
            .contains("does not report this build's input support"),
        "{failed:?}"
    );
    assert!(restart.source.named("launch").is_empty(), "no launch");
    let journal = restart.journal();
    assert_eq!(journal.phase, Phase::RecoveryRequired, "{journal:?}");
    assert!(
        journal
            .errors
            .iter()
            .any(|error| error.contains("unsupported-executable")),
        "{journal:?}"
    );
}

/// Wait until the terminal client's output after byte `offset` contains `expected`.
fn terminal_shows_after(terminal: &Attached, offset: usize, expected: &str) {
    terminal.screen.wait_until(
        &format!("the terminal client to show {expected} after byte {offset}"),
        TIMEOUT,
        |screen| {
            String::from_utf8_lossy(&screen[offset.min(screen.len())..])
                .contains(expected)
                .then_some(())
        },
    );
}

/// Wait until a process that is not this test's child has exited. There is no portable exit
/// notification for an arbitrary PID, so liveness is polled within the deadline.
fn wait_for_exit(pid: u32, what: &str) {
    let deadline = Instant::now() + TIMEOUT;
    while !yinz_process::liveness::has_exited(pid).unwrap() {
        assert!(Instant::now() < deadline, "{what} (PID {pid}) did not exit");
        std::thread::park_timeout(Duration::from_millis(10));
    }
}

/// The SHA-256 of a file's bytes.
fn digest(path: &Path) -> String {
    crate::live_update::artifacts::digest_file(path).unwrap()
}

/// R1/R2 (#258): an update on `channel` of a session with an ordinary terminal client and a
/// native window. Both originals restart in place: the server and terminal client run the
/// published installation, the window really execs its published installation and promotes
/// under its original client, pane content survives in both clients, and both clients type
/// into the pane afterwards without any reattachment.
fn check_mixed_release_update(channel: ReleaseChannel) {
    let mut restart = Restart::start_release(channel);
    let before = restart.inventory();
    let terminal = before
        .clients
        .iter()
        .find(|client| client.supports_update && !client.native_update)
        .expect("the terminal client takes part in the update")
        .id;
    assert_ne!(terminal, restart.native);
    restart
        .first
        .master
        .write_all(b"before-update-terminal\n")
        .unwrap();
    restart.first.wait_for("ECHO-first:before-update-terminal");
    // The window shows the same pane: its first tab, which the typed input below targets.
    restart
        .source
        .screen_showing(None, &["READY-first", "ECHO-first:before-update-terminal"]);
    let offset = restart.first.screen.lock().len();
    let installed_server = ExecutableIdentity::of_path(&restart.fixture.binary).unwrap();
    let installed_window = ExecutableIdentity::of_path(&restart.window.executable).unwrap();
    let prepared_server = digest(&restart.fixture.release().join("yinz"));
    let prepared_window =
        digest(&ShimInstall::prepared(&restart.fixture, &restart.operation).join("yinz"));

    restart.coordinate(None, false);

    let journal = restart.journal();
    assert_eq!(journal.phase, Phase::Complete, "{journal:?}");
    assert_eq!(journal.channel, channel, "{journal:?}");
    for original in [terminal, restart.native] {
        assert!(
            journal.restarted_clients.contains(&original),
            "client {original} restarted: {journal:?}"
        );
    }
    assert!(journal.restart_required.is_empty(), "{journal:?}");
    assert!(journal.disconnected_clients.is_empty(), "{journal:?}");
    let after = restart.inventory();
    assert_ne!(after.server_pid, before.server_pid, "a replacement server");
    wait_for_exit(before.server_pid, "the retired source server");

    // Running images: Publish installed new inodes, and each process runs the published one.
    // The release images are byte copies of the installed executables, so the digests alone
    // cannot tell an updated process from an unchanged one; the identities can.
    let server = ExecutableIdentity::of_path(&restart.fixture.binary).unwrap();
    let window = ExecutableIdentity::of_path(&restart.window.executable).unwrap();
    assert_ne!(
        server, installed_server,
        "Publish replaced the server installation"
    );
    assert_ne!(
        window, installed_window,
        "Publish replaced the window installation"
    );
    assert_eq!(digest(&restart.fixture.binary), prepared_server);
    assert_eq!(digest(&restart.window.executable), prepared_window);
    let launch = restart.source.event("launch");
    assert_eq!(launch.value["failed"], false);
    assert_eq!(identity(&launch.value["executable"]), window);
    let entered = restart.source.event("entered");
    assert_eq!(
        entered.value["pid"], launch.value["pid"],
        "the successor runs in the source's process: a real execve"
    );
    assert_eq!(identity(&entered.value["running"]), window);
    #[cfg(target_os = "linux")]
    for (what, pid, image, published) in [
        (
            "replacement server",
            after.server_pid,
            &server,
            &restart.fixture.binary,
        ),
        (
            "terminal client",
            restart.first.child.id(),
            &server,
            &restart.fixture.binary,
        ),
        (
            "native window",
            restart.source.pid(),
            &window,
            &restart.window.executable,
        ),
    ] {
        assert_eq!(
            &running_image(pid),
            image,
            "the kernel runs the {what}'s published image"
        );
        assert_eq!(
            digest(Path::new(&format!("/proc/{pid}/exe"))),
            digest(published),
            "the {what}'s running bytes"
        );
    }

    // Acknowledgements: the terminal original resumed in the replacement and the window's
    // successor promoted under its original client, consumed under the destination's
    // decision and retired its record.
    assert!(
        after
            .clients
            .iter()
            .any(|client| client.resumed == Some((restart.operation.clone(), terminal))),
        "the terminal original resumed: {after:?}"
    );
    assert_eq!(
        restart.resumed().len(),
        1,
        "the successor attached with the original client's identity"
    );
    restart.source.event("promoted");
    let decision = restart
        .source
        .nth("decision", 0, |value| value["transition"] == "Consume");
    assert_eq!(decision.value["refusal"], Value::Null);
    restart.source.event("consumed");
    assert_eq!(restart.source.event("retired").value["complete"], true);

    // The pane's content migrated: both clients show it again from the replacement.
    for expected in ["READY-first", "ECHO-first:before-update-terminal"] {
        terminal_shows_after(&restart.first, offset, expected);
    }
    restart.source.screen_showing(
        Some("promoted"),
        &["READY-first", "ECHO-first:before-update-terminal"],
    );

    // Input from both clients reaches the pane with no reattachment.
    restart
        .first
        .master
        .write_all(b"after-update-terminal\n")
        .unwrap();
    terminal_shows_after(&restart.first, offset, "ECHO-first:after-update-terminal");
    restart
        .source
        .screen_showing(Some("promoted"), &["ECHO-first:after-update-terminal"]);
    restart.source.type_text("after-update-native");
    restart.source.event("typed");
    restart
        .source
        .screen_showing(Some("promoted"), &["ECHO-first:after-update-native"]);
    terminal_shows_after(&restart.first, offset, "ECHO-first:after-update-native");
    assert_eq!(
        fs::read_to_string(restart.fixture.root.path().join("first-input")).unwrap(),
        "before-update-terminal\nafter-update-terminal\nafter-update-native\n"
    );
    assert!(!restart.source.exited(), "the successor keeps running");
}

#[test]
fn native_restart_mixed_session_prerelease_update() {
    check_mixed_release_update(ReleaseChannel::Prerelease);
}

#[test]
fn native_restart_mixed_session_stable_update() {
    check_mixed_release_update(ReleaseChannel::Stable);
}

/// A remote window's launcher (#260) probes its forward image for exactly this report before
/// exec, so this binary's answer is what every remote restart depends on. It runs the real
/// binary's dispatch in `src/main.rs`, as the native restart cases' installations do.
#[test]
#[cfg(feature = "native-terminal")]
fn native_remote_target_support_probe_is_exact() {
    let runtime = NativeEntryRuntime::new();
    let output = runtime
        .command()
        .arg(yinz_types::update_client::NATIVE_REMOTE_TARGET_SUPPORT_ARG)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        "{\"remote_target\":1}\n"
    );
    yinz_client::update::resume::PinnedExecutable::open(&runtime.binary)
        .unwrap()
        .check_remote_target_support()
        .unwrap();
}
