use super::*;
use crate::live_update::{
    journal::{Participant, Phase, Route, Store},
    transport::Connection,
};

#[path = "client_update_ended.rs"]
mod ended;

/// How far a transfer gets before its coordinator is gone. All servers still run then.
#[derive(Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
enum Interruption {
    /// The source has released its terminals.
    Released,
    /// The replacement has taken them.
    Adopted,
    /// It has the session's name too.
    Named,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct ColdFixture {
    interruption: Option<Interruption>,
    socket: PathBuf,
    data: PathBuf,
    binary: PathBuf,
    operation: String,
    uncertain_adoption: bool,
    /// The source lives and its replacement died; the source's first attempt cannot reach one
    /// supervisor.
    crashed_replacement: bool,
    /// The source lives, and its replacement died with the session's name.
    lost_name: bool,
}

#[test]
#[ignore = "subprocess fixture with an isolated session environment"]
fn cold_recovery_worker() {
    let request: ColdFixture = serde_json::from_slice(
        &fs::read(std::env::var_os("YINZ_TEST_COLD_UPDATE").unwrap()).unwrap(),
    )
    .unwrap();
    let mut store = Store::open(&request.socket, &request.data, &request.operation).unwrap();
    let mut source = Connection::connect(&request.socket).unwrap();
    let original: Inventory = serde_json::from_value(
        source
            .request(&request.operation, SessionCommand::Inventory)
            .unwrap(),
    )
    .unwrap();
    let installation: Installation = serde_json::from_value(
        crate::live_update::participate(
            &yinz_runtime::RuntimePaths::from_process().unwrap(),
            yinz_types::update_client::ParticipantInvocation {
                executable: request.binary.clone(),
                data_dir: Some(request.data.clone()),
                request: ParticipantRequest::Inventory,
            },
        )
        .unwrap(),
    )
    .unwrap();
    store.journal.source = Some(original.clone());
    store.journal.participants.push(Participant {
        installation,
        route: Route::Server,
        state: "prepared".into(),
    });
    // Only the first pane's output has been seen; the second may still be starting.
    let settling = uuid::Uuid::new_v4().to_string();
    settled_session::settle(
        Instant::now() + TIMEOUT,
        |command| source.request(&settling, command).unwrap(),
        |_| {},
    );
    store.journal.migration = Some(
        serde_json::from_value(
            source
                .request(&request.operation, SessionCommand::PrepareMigration)
                .unwrap(),
        )
        .unwrap(),
    );
    store.phase(Phase::Transfer).unwrap();
    source
        .request(
            &request.operation,
            SessionCommand::ReleaseMigration {
                snapshot: store.journal.snapshot.clone(),
                forward_agent_reports: false,
                destination_pane_metadata: false,
            },
        )
        .unwrap();
    Transaction::open(&request.binary, &request.data, &request.operation)
        .unwrap()
        .publish()
        .unwrap();
    store.journal.participants[0].state = "published".into();
    store.save().unwrap();
    let snapshot = store.journal.snapshot.clone();
    if let Some(interruption) = request.interruption {
        if interruption != Interruption::Released {
            let (mut replacement, _) = replace_source(&request, &mut store, &original);
            if interruption == Interruption::Named {
                hand_over_name(&request, &mut source, &mut replacement, &original);
            }
        }
        return;
    }
    if request.crashed_replacement {
        return retry_after_unreachable_supervisor(&request, store, source);
    }
    if request.lost_name {
        return recover_name_from_dead_replacement(&request, store, source, &original);
    }
    if request.uncertain_adoption {
        let mut document: yinz_types::session_migration::SessionMigrationSnapshot =
            serde_json::from_slice(&fs::read(&snapshot).unwrap()).unwrap();
        // Synthetic failure receipt: no destination has consumed these buffers.
        document.ownership[0].1 = yinz_types::session_migration::MigrationOwnership::Adopting;
        crate::live_update::journal::atomic_json(&snapshot, &document).unwrap();
    }
    kill_server(original.server_pid);
    drop(source);
    drop(store);
    if request.uncertain_adoption {
        let error = crate::live_update::coordinator::run(
            &yinz_runtime::RuntimePaths::from_process().unwrap(),
            &request.socket,
            &request.data,
            &request.operation,
        )
        .unwrap_err();
        let error = format!("{error:#}");
        assert!(error.contains("unacknowledged adoption"));
        // Repeating the recovery cannot help, so the refusal names what does.
        assert!(error.contains("yinz pty-host adopt"), "{error}");
        assert!(snapshot.exists());
        assert_eq!(
            Transaction::open(&request.binary, &request.data, &request.operation)
                .unwrap()
                .status(),
            crate::update::transaction::Status::Published
        );
        // Correct only the synthetic receipt, then recover the untouched actual
        // ownership so the fixture leaves no detached supervisors behind.
        let mut document: yinz_types::session_migration::SessionMigrationSnapshot =
            serde_json::from_slice(&fs::read(&snapshot).unwrap()).unwrap();
        document.ownership[0].1 = yinz_types::session_migration::MigrationOwnership::Released;
        crate::live_update::journal::atomic_json(&snapshot, &document).unwrap();
    }
    crate::live_update::coordinator::run(
        &yinz_runtime::RuntimePaths::from_process().unwrap(),
        &request.socket,
        &request.data,
        &request.operation,
    )
    .unwrap();
    // A lost caller acknowledgement does not re-adopt or replay an active source.
    crate::live_update::coordinator::run(
        &yinz_runtime::RuntimePaths::from_process().unwrap(),
        &request.socket,
        &request.data,
        &request.operation,
    )
    .unwrap();
}

/// Ends a server as a crash does, and waits until its process is gone.
fn kill_server(pid: u32) {
    nix::sys::signal::kill(
        nix::unistd::Pid::from_raw(pid as i32),
        nix::sys::signal::Signal::SIGKILL,
    )
    .unwrap();
    let gone = Watched::new(Ok(false));
    std::thread::scope(|scope| {
        let gone = &gone;
        scope.spawn(move || {
            // This server is not our child, so waitpid cannot observe its exit.
            // There is no portable exit notification for an arbitrary PID; poll
            // liveness within the existing deadline and publish the actual result.
            let deadline = Instant::now() + TIMEOUT;
            loop {
                let state = yinz_process::liveness::has_exited(pid)
                    .map_err(|error| format!("server PID {}: {error}", pid));
                let done = !matches!(state, Ok(false));
                *gone.lock() = state;
                if done {
                    return;
                }
                if Instant::now() >= deadline {
                    *gone.lock() = Err(format!(
                        "timed out waiting for server PID {} to exit; last observed alive",
                        pid
                    ));
                    return;
                }
                std::thread::park_timeout(Duration::from_millis(10));
            }
        });
        gone.wait_until_described(
            "server process to exit before recovery",
            TIMEOUT,
            |state| (!matches!(state, Ok(false))).then(|| state.clone()),
            |state| format!("server PID {pid}: {state:?}"),
        )
        .expect("server process to exit before recovery");
    });
}

/// Starts a replacement that takes every terminal, and returns it with its pid.
fn replace_source(
    request: &ColdFixture,
    store: &mut Store,
    original: &Inventory,
) -> (Connection, u32) {
    use crate::live_update::coordinator::{replacement_assets, start_server_at};
    let operation = &request.operation;
    let mut replacement =
        start_server_at(&original.executable, &store.journal.replacement_socket).unwrap();
    replacement
        .initialize(replacement_assets(&store.journal).unwrap())
        .unwrap();
    let identity: yinz_types::session_update::ServerIdentity = serde_json::from_value(
        replacement
            .request(operation, SessionCommand::Identity)
            .unwrap(),
    )
    .unwrap();
    let pid = identity.server_pid;
    store.journal.replacement_identity = Some(identity);
    store.save().unwrap();
    for command in [
        SessionCommand::RestoreClients {
            clients: original.clients.clone(),
        },
        SessionCommand::AdoptMigration {
            snapshot: store.journal.snapshot.clone(),
        },
    ] {
        replacement.request(operation, command).unwrap();
    }
    (replacement, pid)
}

fn hand_over_name(
    request: &ColdFixture,
    source: &mut Connection,
    replacement: &mut Connection,
    original: &Inventory,
) {
    let operation = &request.operation;
    source
        .rename(operation, &format!(".retired-{operation}"))
        .unwrap();
    replacement.rename(operation, &original.session).unwrap();
}

/// The replacement owns every terminal and the session's name when it crashes, and the handoff is
/// not recorded yet. One recovery returns both to the source.
fn recover_name_from_dead_replacement(
    request: &ColdFixture,
    mut store: Store,
    mut source: Connection,
    original: &Inventory,
) {
    use crate::live_update::coordinator::run;
    let operation = &request.operation;
    let (mut replacement, pid) = replace_source(request, &mut store, original);
    hand_over_name(request, &mut source, &mut replacement, original);
    let snapshot = store.journal.snapshot.clone();
    drop(store);
    kill_server(pid);
    drop(replacement);
    run(
        &yinz_runtime::RuntimePaths::from_process().unwrap(),
        &request.socket,
        &request.data,
        operation,
    )
    .unwrap();
    assert!(!snapshot.exists());
    let restored: Inventory = serde_json::from_value(
        source
            .request(operation, SessionCommand::Inventory)
            .unwrap(),
    )
    .unwrap();
    assert_eq!(restored.session, original.session);
    assert_eq!(restored.server_pid, original.server_pid);
}

/// The source refuses the first recovery because it cannot reach one supervisor. It has answered
/// for that terminal, so the replacement's death leaves nothing in doubt and the next one succeeds.
fn retry_after_unreachable_supervisor(request: &ColdFixture, mut store: Store, source: Connection) {
    let mut exited = Command::new("/usr/bin/true").spawn().unwrap();
    let pid = exited.id();
    exited.wait().unwrap();
    store.journal.replacement_identity = Some(yinz_types::session_update::ServerIdentity {
        server_pid: pid,
        server_instance: "crashed replacement".into(),
    });
    store.save().unwrap();
    let snapshot = store.journal.snapshot.clone();
    drop(source);
    drop(store);
    let read = || -> yinz_types::session_migration::SessionMigrationSnapshot {
        serde_json::from_slice(&fs::read(&snapshot).unwrap()).unwrap()
    };
    let run = || {
        crate::live_update::coordinator::run(
            &yinz_runtime::RuntimePaths::from_process().unwrap(),
            &request.socket,
            &request.data,
            &request.operation,
        )
    };
    let socket = read().tabs[1].payload.tiled_panes[0].control_socket.clone();
    let hidden = socket.with_extension("hidden");
    fs::rename(&socket, &hidden).unwrap();
    let error = run().unwrap_err();
    fs::rename(&hidden, &socket).unwrap();
    let ownership = read().ownership;
    assert!(
        ownership.iter().all(
            |(_, owner)| *owner == yinz_types::session_migration::MigrationOwnership::Released
        ),
        "{ownership:?} after {error:#}"
    );
    run().unwrap();
    assert!(!snapshot.exists());
}

#[derive(Clone, Copy, PartialEq)]
enum Failure {
    /// The source died, and nothing had taken its terminals.
    SourceDied,
    UncertainAdoption,
    UnreachableSupervisor,
    ReplacementDiedWithTheName,
}

fn cold_recovery(failure: Failure) {
    let fixture = Fixture::new();
    fs::write(
        fixture.root.path().join("config.kdl"),
        "detachable_panes true\nload_plugins clear-defaults=true\ndefault_mode \"locked\"\nscreensaver false\n",
    )
    .unwrap();
    fixture.start();
    let initial = Attached::start(&fixture);
    initial.wait_for("READY-first");
    // The second pane is in a hidden tab, so its script can still be on its way to writing this
    // file, which has no notification to wait on.
    let pids = ["first", "second"].map(|name| program(&fixture, name));
    let operation = uuid::Uuid::new_v4().to_string();
    let old_inode = fs::metadata(&fixture.binary).unwrap().ino();
    fixture.prepare(&operation);
    run_worker(
        &fixture,
        &ColdFixture {
            interruption: None,
            socket: fixture.socket(),
            data: fixture.data.clone(),
            binary: fixture.binary.clone(),
            operation: operation.clone(),
            uncertain_adoption: failure == Failure::UncertainAdoption,
            crashed_replacement: failure == Failure::UnreachableSupervisor,
            lost_name: failure == Failure::ReplacementDiedWithTheName,
        },
    );
    assert_eq!(fs::metadata(&fixture.binary).unwrap().ino(), old_inode);
    for pid in pids {
        nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), None).unwrap();
    }
    drop(initial);
    let mut resumed = Attached::start(&fixture);
    resumed.screen.wait_until(
        "restored terminal content",
        Duration::from_secs(15),
        |screen| {
            let text = String::from_utf8_lossy(screen);
            if text.contains("READY-first") {
                Some(())
            } else {
                None
            }
        },
    );
    resumed.master.write_all(b"after-cold-recovery\n").unwrap();
    resumed.wait_for("ECHO-first:after-cold-recovery");
    assert_eq!(
        fs::read_to_string(fixture.root.path().join("first-input")).unwrap(),
        "after-cold-recovery\n"
    );
    let journal: crate::live_update::journal::Journal = serde_json::from_slice(
        &fs::read(
            fixture
                .data
                .join("updates")
                .join(operation)
                .join("journal.json"),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(journal.phase, Phase::Failed);
    assert!(journal.source_restored);
    assert_eq!(
        journal.recovery_source_identity.is_some(),
        matches!(failure, Failure::SourceDied | Failure::UncertainAdoption)
    );
}

/// The pid of the program in the pane `name`, once it has started.
fn program(fixture: &Fixture, name: &str) -> i32 {
    let started = Instant::now();
    let path = fixture.root.path().join(format!("{name}-input.pid"));
    loop {
        let written = fs::read_to_string(&path);
        if let Some(pid) = written
            .as_ref()
            .ok()
            .and_then(|pid| pid.trim().parse::<i32>().ok())
        {
            return pid;
        }
        assert!(started.elapsed() < TIMEOUT, "{name}: {written:?}");
        std::thread::park_timeout(Duration::from_millis(10));
    }
}

/// Runs [`cold_recovery_worker`] in the environment of the fixture's sessions.
fn run_worker(fixture: &Fixture, recovery: &ColdFixture) {
    let request = fixture.root.path().join("cold-recovery.json");
    fs::write(&request, serde_json::to_vec(recovery).unwrap()).unwrap();
    let log_path = fixture.root.path().join("cold-recovery.log");
    let log = File::create(&log_path).unwrap();
    let environment = fixture.command();
    let mut command = Command::new(std::env::current_exe().unwrap());
    fixture.root.inherit(&mut command);
    command.env_clear();
    for (key, value) in environment.get_envs() {
        if let Some(value) = value {
            command.env(key, value);
        }
    }
    command
        .current_dir(environment.get_current_dir().unwrap())
        .env("YINZ_TEST_COLD_UPDATE", &request)
        .args([
            "--exact",
            "live_update::tests::client_update_real::cold::cold_recovery_worker",
            "--ignored",
            "--nocapture",
        ])
        .stdin(Stdio::null())
        .stdout(log.try_clone().unwrap())
        .stderr(log);
    let mut child = command.spawn().unwrap();
    let result = Watched::new(None);
    let status = std::thread::scope(|scope| {
        let result = &result;
        let child = &mut child;
        scope.spawn(move || {
            // Child::wait has no timeout and holds the child needed for cleanup.
            // Keep bounded try_wait polling so a stuck worker can be killed and
            // reaped without leaving a scoped waiter blocked indefinitely.
            let deadline = Instant::now() + Duration::from_secs(180);
            loop {
                match child.try_wait() {
                    Ok(Some(status)) => {
                        *result.lock() = Some(Ok(status));
                        return;
                    },
                    Ok(None) => {},
                    Err(error) => {
                        let killed = child.kill();
                        let reaped = child.wait();
                        *result.lock() = Some(Err(format!(
                            "failed to observe worker: {error}; kill: {killed:?}; reap: {reaped:?}"
                        )));
                        return;
                    },
                }
                if Instant::now() >= deadline {
                    let killed = child.kill();
                    let reaped = child.wait();
                    *result.lock() = Some(Err(format!(
                        "timed out after 180s waiting for cold update recovery worker; kill: {killed:?}; reap: {reaped:?}"
                    )));
                    return;
                }
                std::thread::park_timeout(Duration::from_millis(10));
            }
        });
        result.wait_until_described(
            "cold update recovery worker",
            Duration::from_secs(190),
            |state| state.clone(),
            |state| format!(
                "worker outcome: {state:?}; log: {}",
                fs::read_to_string(&log_path).unwrap_or_default()
            ),
        )
    }).unwrap_or_else(|error| panic!(
        "{error}; log: {}",
        fs::read_to_string(&log_path).unwrap_or_default()
    ));
    assert!(
        status.success(),
        "{}",
        fs::read_to_string(log_path).unwrap()
    );
}

#[test]
fn cold_update_recovers_released_source_after_process_death() {
    cold_recovery(Failure::SourceDied);
}

#[test]
fn crashed_replacement_then_unreachable_supervisor_is_retryable() {
    cold_recovery(Failure::UnreachableSupervisor);
}

#[test]
fn cold_update_refuses_unacknowledged_adoption_without_deleting_backups() {
    cold_recovery(Failure::UncertainAdoption);
}

#[test]
fn replacement_that_died_with_the_session_name_is_rolled_back_by_one_recovery() {
    cold_recovery(Failure::ReplacementDiedWithTheName);
}
