//! A `yinz terminal --remote` native window updated in place over real SSH (#260). Run with:
//! cargo build --example native_restart
//! cargo x remote-test --build --update-fixtures
//! cargo x remote-test --test -- --exact live_update::tests::client_update_real::sequential_ssh::native_window::<case>
//!
//! The window is the production window without a surface, from the `native_restart` shim
//! installed as the window's own client installation on this host (see `native_restart.rs`).
//! Its session runs in the SSH container, beside a same-named local session that must stay
//! untouched. The remote server's own coordinator updates it; the window takes part through
//! its forward, execs its published installation, and the successor reattaches to the recorded
//! host with the recorded SSH environment, then promotes over that forward.
use super::super::native::write_receipt;
use super::super::native_restart::{shim_binary, Event, Proc, HOLDS_ENV, SURFACE_ENV, YINZ_ENV};
use super::*;
use yinz_types::session_update::Command as SessionCommand;

/// A remote window over the shim installation, and the sessions it lives beside.
pub(super) struct RemoteWindow {
    sessions: Sessions,
    /// The window's installed executable, which Publish replaces.
    executable: PathBuf,
    /// The window's `XDG_DATA_HOME`.
    xdg: PathBuf,
    operation: String,
    release: crate::update::Release,
    source: Proc,
    /// The window's `remote_transport`.
    transport: &'static str,
    /// The window's original client on the remote server.
    native: ClientId,
    /// The local session's server before the update.
    local_before: Inventory,
    /// How many shim installations were staged, for fresh candidate directories.
    staged: usize,
}

impl RemoteWindow {
    /// Start both sessions, stage the remote server and the window's shim installation for an
    /// update on `channel`, and attach the remote window with the ordering points `holds`,
    /// whose first `failures` execs fail.
    fn start(channel: ReleaseChannel, holds: &str, failures: usize) -> Self {
        Self::start_over("ssh", channel, holds, failures)
    }

    /// [`Self::start`] with this `remote_transport`.
    fn start_over(
        transport: &'static str,
        channel: ReleaseChannel,
        holds: &str,
        failures: usize,
    ) -> Self {
        let mut window = Self::staged(Sessions::new(), transport, channel);
        window.source = window.spawn_source(holds, failures);
        window.source.event("attached");
        window.native = window.remote_native(|client| client.resumed.is_none());
        window
    }

    /// Attach the window to the local session of `sessions`, then let `switch` move it to the
    /// remote one. An update on `channel` is staged for its new host.
    #[cfg(feature = "native-terminal")]
    pub(super) fn switched(
        sessions: Sessions,
        channel: ReleaseChannel,
        switch: impl FnOnce(&Sessions, &mut Proc),
    ) -> Self {
        let mut window = Self::staged(sessions, "ssh", channel);
        let mut command = native_switch::window(&window.sessions, &window.executable);
        command.env("XDG_DATA_HOME", &window.xdg);
        let log = window.sessions.local.root.path().join("source.log");
        window.source = Proc::spawn("source", command, log);
        switch(&window.sessions, &mut window.source);
        window.native = window.remote_native(|client| client.resumed.is_none());
        // The palette's discovery connections leave. The local bookmark stays
        // parked until the window restarts on the remote session.
        observe("one remote forward and the parked local bookmark", || {
            let local = window.sessions.peer(false).0.inventory(&window.operation);
            let forwards = Self::forwards_of(window.source.pid()).len();
            (local.clients.len() == 1 && forwards == 1).then_some(())
        });
        window
    }

    /// Stage an update on `channel` for the remote server of `sessions` and for a window's shim
    /// installation, before that window opens.
    fn staged(sessions: Sessions, transport: &'static str, channel: ReleaseChannel) -> Self {
        let executable = {
            let directory = sessions.local.executables().join("window");
            fs::create_dir(&directory).unwrap();
            let executable = directory.join("yinz");
            yinz_test_support::copy_executable(&shim_binary(), &executable);
            executable.canonicalize().unwrap()
        };
        let xdg = sessions.local.root.path().join("window-xdg");
        yinz_runtime::builtin_generation::install(&xdg.join("yinz")).unwrap();
        let operation = uuid::Uuid::new_v4().to_string();
        let release = crate::update::Release {
            channel,
            source: None,
            tag_name: sessions.version.clone(),
            assets: vec![],
        };
        let local_before = sessions.peer(false).0.inventory(&operation);
        let mut window = Self {
            source: Proc::spawn(
                "placeholder",
                Command::new("/usr/bin/true"),
                sessions.local.root.path().join("placeholder.log"),
            ),
            sessions,
            executable,
            xdg,
            operation,
            release,
            transport,
            native: ClientId::new(0),
            local_before,
            staged: 0,
        };
        window.stage();
        window
    }

    /// Stage this operation: the remote server's prepared release and journal, and the
    /// window installation's prepared shim and receipt.
    fn stage(&mut self) {
        let far = &self.sessions.far;
        remote(&format!(
            "rm -rf {f}/candidate; mkdir -p {f}/candidate; cp {} {f}/candidate/yinz; \
             cp -R {f}/data/plugins {f}/candidate/",
            quote(mounted(&self.sessions.remote_binary).to_str().unwrap()),
            f = far.display()
        ));
        self.sessions.prepare_far_with(&Preparation {
            executable: far.join("yinz"),
            data: far.join("data"),
            candidate: far.join("candidate"),
            socket: Some(self.sessions.remote_socket.clone()),
            operation: self.operation.clone(),
            release: self.release.clone(),
            channel: self.release.channel,
        });
        self.staged += 1;
        let prepared = self
            .sessions
            .local
            .executables()
            .join(format!("window-release-{}", self.staged));
        fs::create_dir(&prepared).unwrap();
        yinz_test_support::copy_executable(&shim_binary(), &prepared.join("yinz"));
        yinz_runtime::builtin_generation::install(&prepared).unwrap();
        let data = self.xdg.join("yinz");
        drop(Transaction::prepare(&prepared, &self.executable, &data, &self.operation).unwrap());
        write_receipt(&data, &self.executable, &self.operation, &self.release);
    }

    /// `PATH` with the fixture's ssh first, as the launcher's configured environment has it.
    fn path(&self) -> String {
        format!(
            "{}:{}",
            self.sessions.local.root.path().join("ssh-bin").display(),
            std::env::var("PATH").unwrap()
        )
    }

    fn spawn_source(&self, holds: &str, failures: usize) -> Proc {
        let mut command = self.sessions.local.isolated_command(&self.executable);
        command
            .env("PATH", self.path())
            .env("XDG_DATA_HOME", &self.xdg)
            .env(YINZ_ENV, &self.sessions.local.binary)
            .env(SURFACE_ENV, "headless")
            .env(HOLDS_ENV, holds)
            .args([
                "source",
                "--remote",
                HOST,
                "--transport",
                self.transport,
                "--session",
                SESSION,
                "--fail-execs",
                &failures.to_string(),
            ]);
        Proc::spawn(
            "source",
            command,
            self.sessions.local.root.path().join("source.log"),
        )
    }

    fn remote_inventory(&self) -> Inventory {
        self.sessions.peer(true).0.inventory(&self.operation)
    }

    /// The remote server's native remote participant that `accept` picks.
    fn remote_native(
        &self,
        accept: impl Fn(&yinz_types::session_update::Client) -> bool + Sync,
    ) -> ClientId {
        observe("a remote native participant on the remote server", || {
            self.remote_inventory()
                .clients
                .into_iter()
                .find(|client| client.native_update && client.native_remote && accept(client))
                .map(|client| {
                    assert!(client.supports_update && client.supports_source_update);
                    client.id
                })
        })
    }

    /// Start the remote server's own coordinator for this operation.
    fn update(&self) {
        let command = match self.release.channel {
            ReleaseChannel::Stable => SessionCommand::Start,
            ReleaseChannel::Prerelease => SessionCommand::StartPrerelease,
        };
        let (mut peer, _forward) = self.sessions.peer(true);
        peer.inventory(&self.operation);
        peer.request(&self.operation, command).unwrap();
    }

    /// Wait for the journal to reach one of `phases`.
    fn journal_in(&self, phases: &[Phase]) -> Journal {
        observe("the remote coordinator's journal", || {
            let journal = self.sessions.journal(true, &self.operation);
            phases.contains(&journal.phase).then_some(journal)
        })
    }

    /// When this test first saw the remote coordinator record `client` as restarted. The
    /// coordinator records it only once its `NativeLaunch` request has returned and the
    /// successor is ready, so a launch reply that never arrived delays it by the server's
    /// 30-second request window.
    fn restarted_at(&self, client: ClientId) -> Instant {
        let journal = observe("the remote coordinator's restart of the window", || {
            let journal = self.sessions.journal(true, &self.operation);
            let ended = matches!(
                journal.phase,
                Phase::Complete | Phase::Failed | Phase::RecoveryRequired
            );
            (journal.restarted_clients.contains(&client) || ended).then_some(journal)
        });
        let at = Instant::now();
        assert!(journal.restarted_clients.contains(&client), "{journal:?}");
        at
    }

    /// The local session's server, clients and panes are untouched: a remote window's update
    /// and reconnections never reach a same-named local session.
    fn local_untouched(&self) {
        let after = self.sessions.peer(false).0.inventory(&self.operation);
        assert_eq!(after.server_instance, self.local_before.server_instance);
        assert_eq!(after.server_pid, self.local_before.server_pid);
        assert_eq!(after.running_version, self.local_before.running_version);
        assert!(
            after.clients.is_empty(),
            "no window attached to the local session: {:?}",
            after.clients
        );
        self.sessions.alive(false, self.sessions.pid(false));
        let input = self.sessions.local.root.path().join("input");
        assert!(!input.exists(), "input reached the local session");
    }

    /// The successor really replaced the window's image, promoted under the original client,
    /// consumed and retired its record. Returns the launch event.
    fn restarted_in_place(&self) -> Event {
        let launch = self.source.event("launch");
        assert_eq!(launch.value["failed"], false);
        let entered = self.source.event("entered");
        assert_eq!(
            entered.value["pid"], launch.value["pid"],
            "the successor runs in the window's process: a real execve"
        );
        self.source.event("promoted");
        let decision = self
            .source
            .nth("decision", 0, |value| value["transition"] == "Consume");
        assert_eq!(decision.value["refusal"], serde_json::Value::Null);
        self.source.event("consumed");
        assert_eq!(self.source.event("retired").value["complete"], true);
        launch
    }

    /// The children of `pid` that serve a forward: `ssh`, or the helper of a tunnel. Each comes with
    /// its name.
    fn forwards_of(pid: u32) -> Vec<(nix::unistd::Pid, String)> {
        let mut forwards = Vec::new();
        for entry in fs::read_dir("/proc").unwrap().flatten() {
            let Ok(stat) = fs::read_to_string(entry.path().join("stat")) else {
                continue;
            };
            // pid (comm) state ppid ...
            let Some((head, rest)) = stat.rsplit_once(") ") else {
                continue;
            };
            let comm = head
                .split_once(" (")
                .map(|(_, comm)| comm)
                .unwrap_or_default();
            let ppid: u32 = rest
                .split_whitespace()
                .nth(1)
                .and_then(|ppid| ppid.parse().ok())
                .unwrap_or_default();
            let arguments = fs::read(entry.path().join("cmdline")).unwrap_or_default();
            let helper = arguments
                .split(|byte| *byte == 0)
                .any(|argument| argument == b"remote-tunnel");
            if ppid == pid && (comm == "ssh" || helper) {
                let child: i32 = entry.file_name().to_string_lossy().parse().unwrap();
                let name = if helper { "remote-tunnel" } else { "ssh" };
                forwards.push((nix::unistd::Pid::from_raw(child), name.to_owned()));
            }
        }
        forwards
    }

    /// Interrupt every forward of `pid`.
    fn kill_forwards_of(pid: u32) -> usize {
        let forwards = Self::forwards_of(pid);
        for (forward, _) in &forwards {
            let _ = nix::sys::signal::kill(*forward, nix::sys::signal::Signal::SIGKILL);
        }
        forwards.len()
    }

    /// The window's one forward, which its transport serves.
    fn forward(&self) -> nix::unistd::Pid {
        let forwards = Self::forwards_of(self.source.pid());
        let name = match self.transport {
            "quic" => "remote-tunnel",
            _ => "ssh",
        };
        assert_eq!(forwards.len(), 1, "{forwards:?}");
        assert_eq!(forwards[0].1, name);
        forwards[0].0
    }
}

fn restarts_remote_window_in_place(transport: &'static str, channel: ReleaseChannel) {
    restarts_in_place(RemoteWindow::start_over(transport, channel, "", 0));
}

/// The full in-place update of `window`, then a repeat update of the promoted successor.
pub(super) fn restarts_in_place(mut window: RemoteWindow) {
    let forward = window.forward();
    assert_eq!(
        window.local_before.clients.len(),
        0,
        "the same-named local session has no clients"
    );
    let before = window.remote_inventory();
    window.update();
    let restarted = window.restarted_at(window.native);
    let journal = window.journal_in(&[Phase::Complete, Phase::Failed, Phase::RecoveryRequired]);
    assert_eq!(journal.phase, Phase::Complete, "{journal:?}");
    assert!(journal.errors.is_empty(), "{journal:?}");
    assert_eq!(journal.restarted_clients, vec![window.native]);
    assert!(journal.disconnected_clients.is_empty(), "{journal:?}");
    let launch = window.restarted_in_place();
    assert_ne!(window.forward(), forward, "the successor has its own");
    // The window ended its forward once the session had its reply, so the coordinator's
    // `NativeLaunch` request returned with `Restarting`: it did not wait out the server's
    // 30-second request window before recording the restart. The successor's promotion cannot
    // show this, since it uses the grant with the replacement directly.
    let waited = restarted.saturating_duration_since(launch.at);
    assert!(
        waited < Duration::from_secs(20),
        "the coordinator recorded the restart {waited:?} after the launch"
    );
    let after = window.remote_inventory();
    assert_ne!(after.server_instance, before.server_instance);
    assert_eq!(after.running_version, window.sessions.version);
    let successor = after
        .clients
        .iter()
        .find(|client| client.resumed == Some((window.operation.clone(), window.native)))
        .expect("the successor resumed the original client");
    assert!(
        successor.native_update && successor.native_remote,
        "the promoted successor is still a remote native participant: {successor:?}"
    );
    window.local_untouched();
    // The successor's input reaches the remote pane through its own forward.
    window.source.type_text("AFTER-REMOTE-UPDATE");
    window
        .source
        .screen_showing(None, &["ECHO-REMOTE:AFTER-REMOTE-UPDATE"]);

    // A second update restarts the promoted successor remotely again.
    let successor = successor.id;
    window.operation = uuid::Uuid::new_v4().to_string();
    window.native = successor;
    window.stage();
    window.update();
    let journal = window.journal_in(&[Phase::Complete, Phase::Failed, Phase::RecoveryRequired]);
    assert_eq!(journal.phase, Phase::Complete, "{journal:?}");
    assert_eq!(journal.restarted_clients, vec![successor]);
    // The successor has no exec seam: its second restart execs the published shim, whose
    // successor enters, promotes and retires again in the same process.
    let entered = window.source.nth("entered", 1, |_| true);
    assert_eq!(entered.value["pid"], window.source.pid());
    window
        .source
        .nth("retired", 1, |value| value["complete"] == true);
    window.remote_native(|client| client.resumed == Some((window.operation.clone(), successor)));
    window.forward();
    window.local_untouched();
}

#[test]
#[ignore = "requires Docker SSH fixture, --build --update-fixtures and the native_restart example"]
fn stable_update_restarts_remote_window_in_place() {
    restarts_remote_window_in_place("ssh", ReleaseChannel::Stable);
}

#[test]
#[ignore = "requires Docker SSH fixture, --build --update-fixtures and the native_restart example"]
fn prerelease_update_restarts_remote_window_in_place() {
    restarts_remote_window_in_place("ssh", ReleaseChannel::Prerelease);
}

#[test]
#[ignore = "requires Docker SSH fixture, --build --update-fixtures and the native_restart example"]
fn prerelease_update_restarts_quic_window_in_place() {
    restarts_remote_window_in_place("quic", ReleaseChannel::Prerelease);
}

#[test]
#[ignore = "requires Docker SSH fixture, --build --update-fixtures and the native_restart example"]
fn same_named_local_session_is_untouched() {
    let window = RemoteWindow::start(ReleaseChannel::Prerelease, "", 0);
    // Before any update, the window attached only to the remote session.
    window.local_untouched();
    window.update();
    let journal = window.journal_in(&[Phase::Complete, Phase::Failed, Phase::RecoveryRequired]);
    assert_eq!(journal.phase, Phase::Complete, "{journal:?}");
    window.restarted_in_place();
    // The successor's admission and promotion went to the remote host only.
    window.local_untouched();
    let local = window.sessions.peer(false).0.inventory(&window.operation);
    assert!(local.clients.iter().all(|client| client.resumed.is_none()));
}

/// RP260-4: the successor's forward is lost between preparation and promotion. The successor
/// falls back to the session on the recorded host, keeps the record, and the window works.
#[test]
#[ignore = "requires Docker SSH fixture, --build --update-fixtures and the native_restart example"]
fn interrupted_forward_recovers_to_the_recorded_host() {
    let mut window = RemoteWindow::start(ReleaseChannel::Prerelease, "before-promotion", 0);
    window.update();
    let hold = window.source.event("hold");
    assert_eq!(hold.value["point"], "before-promotion");
    let successor = hold.value["pid"].as_u64().unwrap() as u32;
    assert!(
        RemoteWindow::kill_forwards_of(successor) > 0,
        "the successor's admission forward is its own ssh"
    );
    window.source.release();
    let fallback = window.source.event("fallback");
    assert!(
        fallback.value["error"].as_str().is_some(),
        "{:?}",
        fallback.value
    );
    // The fallback reattached to the remote session as a participant, never locally.
    window.remote_native(|client| client.resumed.is_none());
    let journal = window.journal_in(&[Phase::Complete, Phase::Failed, Phase::RecoveryRequired]);
    assert_ne!(journal.phase, Phase::Complete, "{journal:?}");
    let record = PathBuf::from(
        window.source.event("launch").value["record"]
            .as_str()
            .unwrap(),
    );
    assert!(record.exists(), "the record stays for a newer attempt");
    window.local_untouched();
}

/// RP260-4: the source window's forward is lost while its prepared restart is held. The
/// restart ends, the record is kept, and the window reconnects to the target on its host.
#[test]
#[ignore = "requires Docker SSH fixture, --build --update-fixtures and the native_restart example"]
fn interrupted_forward_while_held_reconnects_to_the_target() {
    let mut window = RemoteWindow::start(ReleaseChannel::Prerelease, "source-held", 0);
    window.update();
    let hold = window.source.event("hold");
    assert_eq!(hold.value["point"], "source-held");
    assert!(RemoteWindow::kill_forwards_of(window.source.pid()) > 0);
    window.source.release();
    let failed = window.source.event("restart-failed");
    assert!(
        failed.value["error"]
            .as_str()
            .is_some_and(|error| error.contains("lost during the native restart")),
        "{:?}",
        failed.value
    );
    assert!(window.source.named("launch").is_empty(), "nothing launched");
    window.journal_in(&[Phase::Complete, Phase::Failed, Phase::RecoveryRequired]);
    window.remote_native(|client| client.resumed.is_none() && client.id != window.native);
    window.local_untouched();
}

/// A failed exec reconnects through a fresh forward to the session on the window's host.
#[test]
#[ignore = "requires Docker SSH fixture, --build --update-fixtures and the native_restart example"]
fn failed_exec_reconnects_to_the_remote_session() {
    let window = RemoteWindow::start(ReleaseChannel::Prerelease, "", 1);
    window.update();
    let launch = window.source.event("launch");
    assert_eq!(launch.value["failed"], true);
    window.source.event("restart-failed");
    let journal = window.journal_in(&[Phase::Complete, Phase::Failed, Phase::RecoveryRequired]);
    assert_eq!(journal.phase, Phase::RecoveryRequired, "{journal:?}");
    let record = PathBuf::from(launch.value["record"].as_str().unwrap());
    assert!(record.exists(), "the record stays for `--resume-client`");
    // The reconnected window is a remote participant of the replacement.
    window.remote_native(|client| client.resumed.is_none() && client.id != window.native);
    window.local_untouched();
}
