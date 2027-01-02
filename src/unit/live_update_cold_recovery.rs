use super::*;
use std::collections::BTreeMap;
use yinz_types::{
    internal_ids::{PluginId, TabId, TerminalId},
    pane_id::PaneId,
    session_migration::*,
};

#[test]
fn tracking_cleanup_failures_identify_the_recovery_path_and_retain_the_cause() {
    let root = yinz_test_support::SyncedFixture::new().unwrap();
    let operation = uuid::Uuid::new_v4().to_string();
    let store = Store::open(&root.path().join("session"), root.path(), &operation).unwrap();
    for (reason, expected) in [
        (TrackingLoss::ColdRecovery, "cold recovery"),
        (TrackingLoss::RetiredSource, "retired source"),
        (TrackingLoss::LegacyReplacement, "replacement"),
    ] {
        let error = forget_agent_tracking(&store, reason).unwrap_err();
        assert!(error.to_string().contains(expected), "{error:#}");
        assert!(
            error.downcast_ref::<std::io::Error>().is_some(),
            "{error:#}"
        );
    }
}

#[test]
fn cold_release_discards_destination_mappings_and_preserves_terminal_state() {
    let root = yinz_test_support::SyncedFixture::new().unwrap();
    let operation = uuid::Uuid::new_v4().to_string();
    let store = Store::open(&root.path().join("session"), root.path(), &operation).unwrap();
    let tab = TabId::new(1);
    let terminal = PaneId::Terminal(TerminalId::new(1));
    let plugin = PaneId::Plugin(PluginId::new(2));
    let mut snapshot = SessionMigrationSnapshot {
        terminals: vec![],
        format: SESSION_MIGRATION_FORMAT,
        operation: store.journal.operation.clone(),
        inventory: SessionMigrationInventory {
            format: SESSION_MIGRATION_FORMAT,
            session_name: "session".into(),
            instance_id: "source".into(),
            tabs: vec![TabInventory {
                tab_id: tab,
                title: "retained".into(),
                panes: vec![terminal, plugin],
            }],
            clients: vec![],
            remote_hosts: vec![],
            global_last_active_tab: tab,
            tab_group_preferences: vec![],
            paneless_plugins: vec![],
            display_size: None,
        },
        phase: MigrationPhase::Adopted,
        tabs: vec![MigrationTab {
            source_tab_id: tab,
            slots: vec![terminal, plugin],
            payload: Default::default(),
            terminal_states: vec![(terminal, serde_json::json!({"retained": "terminal state"}))],
            local_replay: vec![(terminal, b"retained output".to_vec())],
            state: TabState {
                focus_pane: Some(plugin),
                fullscreen: Some(plugin),
                ..Default::default()
            },
        }],
        mapping: SessionMigrationMap {
            tabs: vec![(tab, TabId::new(9))],
            panes: vec![
                (terminal, PaneId::Terminal(TerminalId::new(8))),
                (plugin, PaneId::Plugin(PluginId::new(9))),
            ],
        },
        errors: vec!["replacement exited".into()],
        ownership: vec![(
            terminal,
            MigrationOwnership::Destination {
                terminal_id: TerminalId::new(8),
            },
        )],
    };
    let tracked = yinz_types::data::WarpedPane {
        agent: Some(idle_codex()),
        agent_tracking: Some(idle_codex_tracking()),
        agent_input: Some(yinz_types::data::WarpedAgentInput {
            kind: "codex".into(),
            conversation: "conversation".into(),
            consumed: true,
        }),
        ..Default::default()
    };
    snapshot.tabs[0].payload.tiled_panes = vec![tracked.clone()];
    snapshot.tabs[0].payload.floating_panes = vec![tracked];
    journal::atomic_json(&store.journal.snapshot, &snapshot).unwrap();
    release_cold_snapshot(&store).unwrap();
    // A live source that kept the public name replayed every hook, so tracking stays.
    let released = read_recovery_snapshot(&store.journal.snapshot).unwrap();
    let payload = &released.tabs[0].payload;
    for pane in payload.tiled_panes.iter().chain(&payload.floating_panes) {
        assert_eq!(pane.agent_tracking, Some(idle_codex_tracking()));
        assert!(pane.agent_input.is_some());
    }
    forget_agent_tracking(&store, TrackingLoss::LegacyReplacement).unwrap();
    let legacy = read_recovery_snapshot(&store.journal.snapshot).unwrap();
    let payload = &legacy.tabs[0].payload;
    for pane in payload.tiled_panes.iter().chain(&payload.floating_panes) {
        assert!(pane.agent_tracking.is_none());
        assert!(pane.agent_input.is_some());
    }
    // Hooks reached no server while the source was dead. Only fresh hooks restore readiness.
    forget_agent_tracking(&store, TrackingLoss::ColdRecovery).unwrap();
    let released = read_recovery_snapshot(&store.journal.snapshot).unwrap();
    let payload = &released.tabs[0].payload;
    for pane in payload.tiled_panes.iter().chain(&payload.floating_panes) {
        assert!(pane.agent_tracking.is_none());
        assert!(pane.agent_input.is_none());
        assert_eq!(pane.agent, Some(idle_codex()));
    }
    let expected = &mut snapshot.tabs[0].payload;
    for pane in expected
        .tiled_panes
        .iter_mut()
        .chain(expected.floating_panes.iter_mut())
    {
        pane.agent_tracking = None;
        pane.agent_input = None;
    }
    assert_eq!(released.phase, MigrationPhase::Released);
    assert_eq!(released.mapping, SessionMigrationMap::default());
    assert!(released.errors.is_empty());
    assert_eq!(
        released.ownership,
        vec![(terminal, MigrationOwnership::Released)]
    );
    assert_eq!(
        serde_json::to_value(&released.tabs).unwrap(),
        serde_json::to_value(&snapshot.tabs).unwrap()
    );
    assert_eq!(released.inventory, snapshot.inventory);
}

fn idle_codex() -> yinz_types::agent::AgentInfo {
    yinz_types::agent::AgentInfo {
        kind: "codex".into(),
        state: yinz_types::agent::AgentState::Idle,
        source: yinz_types::agent::AgentSource::Reported,
        detail: None,
        waiting_on: None,
        wait_reason: None,
        wait_needs_a_person: false,
        cwd: None,
        session_id: Some("conversation".into()),
        run_id: None,
    }
}

fn idle_codex_tracking() -> yinz_types::agent::tracking::AgentTrackingHandoff {
    use yinz_types::agent::tracking::{AgentTrackingHandoff, LifecycleState};
    AgentTrackingHandoff {
        agent: idle_codex(),
        agent_start_cwd: None,
        launch_settings: Default::default(),
        agent_settings: Default::default(),
        session_usage: None,
        input_revision: 0,
        input_consumed: Some(true),
        lifecycle: Some(LifecycleState {
            kind: "codex".into(),
            conversation: "conversation".into(),
            claude: Default::default(),
            input_revision: Some(0),
            ended_turn: None,
            closeout_turn: None,
            claude_prompt_id: None,
            claude_confirmation: None,
            claude_previous_prompt_id: None,
            agy_confirmation: None,
            claude_background: None,
            background_work: None,
            composer: None,
            claude_notifications: Default::default(),
            last_message: None,
        }),
        dialog_input: None,
        worker_waits: None,
        permission_wait: None,
        launch: None,
        submissions: Default::default(),
        events: Default::default(),
    }
}

#[test]
fn retired_update_releases_claim_and_allows_another_installation() {
    recover_retired_source_update(true, false);
}

#[test]
fn retired_update_explicit_recovery_restores_missing_socket_directory() {
    recover_retired_source_update(false, false);
}

#[test]
fn retired_update_source_cleanup_failure_is_retryable() {
    recover_retired_source_update(false, true);
}

fn recover_retired_source_update(automatic: bool, fail_cleanup: bool) {
    use std::fs;
    use update::transaction::Transaction;
    let root = yinz_test_support::SyncedFixture::new().unwrap();
    let data = root.path().join("data");
    let binary = root.path().join("yinz");
    let release = root.path().join("release");
    fs::create_dir_all(release.join("plugins/builtins")).unwrap();
    fs::write(&binary, "old").unwrap();
    fs::write(release.join("yinz"), "new").unwrap();
    fs::write(release.join("plugins/builtins/test.scm"), "new plugin").unwrap();
    let operation = uuid::Uuid::new_v4().to_string();
    let mut transaction = Transaction::prepare(&release, &binary, &data, &operation).unwrap();
    transaction.publish().unwrap();
    drop(transaction);
    let runtime = root.path().join("runtime");
    fs::create_dir(&runtime).unwrap();
    let mut store =
        Store::open_with_source(&runtime.join("session"), &data, &operation, true).unwrap();
    let checkout = store.directory.join("source/checkout");
    let artifacts = store.directory.join("source-artifacts");
    fs::create_dir_all(checkout.join("target")).unwrap();
    fs::write(checkout.join("target/build-output"), "build output").unwrap();
    if fail_cleanup {
        // A file at the directory path reliably fails removal, even as root.
        fs::write(&artifacts, "obstruction").unwrap();
    } else {
        fs::create_dir(&artifacts).unwrap();
        fs::write(artifacts.join("package"), "packaged artifacts").unwrap();
    }
    let journal_path = store.directory.join("journal.json");
    // Use a reaped child, not a guessed nonexistent PID.
    let mut child = std::process::Command::new("/usr/bin/true").spawn().unwrap();
    let pid = child.id();
    child.wait().unwrap();
    let identity = yinz_types::session_update::ServerIdentity {
        server_pid: pid,
        server_instance: "retired".into(),
    };
    store.journal.source = Some(Inventory {
        session: "session".into(),
        server_pid: pid,
        server_instance: "retired".into(),
        executable: binary.clone(),
        running_version: "1.0.0".into(),
        running_binary_sha256: None,
        assets: Default::default(),
        configuration: serde_json::Value::String(String::new()),
        themes: None,
        clients: vec![],
    });
    store.journal.replacement_identity = Some(identity);
    store.journal.handoff_committed = true;
    store.journal.participants.push(Participant {
        installation: Installation {
            host: "local".into(),
            executable: binary.clone(),
            data_dir: data.clone(),
            running_version: "1.0.0".into(),
            installed_version: "2.0.0".into(),
            target: "test".into(),
            capabilities: capabilities(),
        },
        route: Route::Server,
        state: ParticipantState::Published,
    });
    store.phase(Phase::RecoveryRequired).unwrap();
    // A still-live recorded process must keep the backup and ownership claim.
    store
        .journal
        .replacement_identity
        .as_mut()
        .unwrap()
        .server_pid = std::process::id();
    assert!(finish_retired(
        &yinz_runtime::RuntimePaths::from_process().unwrap(),
        &mut store,
        None
    )
    .is_err());
    assert_eq!(
        Transaction::open(&binary, &data, &operation)
            .unwrap()
            .status(),
        update::transaction::Status::Published
    );
    store
        .journal
        .replacement_identity
        .as_mut()
        .unwrap()
        .server_pid = pid;
    store.save().unwrap();
    drop(store);
    fs::remove_dir(&runtime).unwrap();
    if fail_cleanup {
        let error = crate::live_update::recover_operation(
            &yinz_runtime::RuntimePaths::from_process().unwrap(),
            &data,
            &operation,
        )
        .unwrap_err();
        assert!(format!("{error:#}").contains("clean committed source build artifacts"));
        let journal: Journal = serde_json::from_slice(&fs::read(&journal_path).unwrap()).unwrap();
        assert_ne!(journal.phase, Phase::Complete);
        fs::remove_file(&artifacts).unwrap();
    }
    if automatic {
        update::transaction::recover_standalone(
            &yinz_runtime::RuntimePaths::from_process().unwrap(),
            &binary,
            &data,
        )
        .unwrap();
    } else {
        crate::live_update::recover_operation(
            &yinz_runtime::RuntimePaths::from_process().unwrap(),
            &data,
            &operation,
        )
        .unwrap();
    }
    assert!(runtime.is_dir());
    assert!(!checkout.exists());
    assert!(!artifacts.exists());
    let journal: Journal = serde_json::from_slice(&fs::read(&journal_path).unwrap()).unwrap();
    assert_eq!(journal.phase, Phase::Complete);
    assert_eq!(fs::read_to_string(&binary).unwrap(), "new");
    let mut retry = Transaction::prepare(&release, &binary, &data, "standalone-retry").unwrap();
    retry.rollback().unwrap();
}

fn terminal_id(id: u32) -> PaneId {
    PaneId::Terminal(TerminalId::new(id))
}

/// What a source saves before it asks for a single address: the inventory and nothing else.
fn prepared_snapshot(operation: &str, panes: Vec<PaneId>) -> SessionMigrationSnapshot {
    let tab = TabId::new(1);
    SessionMigrationSnapshot {
        format: SESSION_MIGRATION_FORMAT,
        operation: operation.into(),
        inventory: SessionMigrationInventory {
            format: SESSION_MIGRATION_FORMAT,
            session_name: "session".into(),
            instance_id: "source".into(),
            tabs: vec![TabInventory {
                tab_id: tab,
                title: "tab".into(),
                panes,
            }],
            clients: vec![],
            remote_hosts: vec![],
            global_last_active_tab: tab,
            tab_group_preferences: vec![],
            paneless_plugins: vec![],
            display_size: None,
        },
        phase: MigrationPhase::Prepared,
        tabs: vec![],
        mapping: Default::default(),
        errors: vec![],
        ownership: vec![],
        terminals: vec![],
    }
}

/// The same once its terminals are released, with one payload for each of `panes`.
fn released_snapshot(
    operation: &str,
    panes: Vec<(PaneId, yinz_types::data::WarpedPane)>,
) -> SessionMigrationSnapshot {
    let (slots, payloads): (Vec<_>, Vec<_>) = panes.into_iter().unzip();
    let mut snapshot = prepared_snapshot(operation, slots.clone());
    snapshot.phase = MigrationPhase::Released;
    snapshot.ownership = slots
        .iter()
        .map(|id| (*id, MigrationOwnership::Released))
        .collect();
    snapshot.tabs = vec![MigrationTab {
        source_tab_id: TabId::new(1),
        terminal_states: slots
            .iter()
            .map(|id| (*id, serde_json::Value::Null))
            .collect(),
        slots,
        payload: yinz_types::data::WarpedTab {
            tiled_panes: payloads,
            ..Default::default()
        },
        local_replay: vec![],
        state: Default::default(),
    }];
    snapshot
}

fn supervised_by(pid: u32) -> TerminalOwner {
    TerminalOwner::Supervisor {
        pid,
        incarnation: None,
    }
}

/// A reaped child: a process that is certainly gone, unlike a guessed pid.
fn exited_pid() -> u32 {
    let mut child = std::process::Command::new("/usr/bin/true").spawn().unwrap();
    child.wait().unwrap();
    child.id()
}

fn held_payload() -> yinz_types::data::WarpedPane {
    yinz_types::data::WarpedPane {
        held: Some(yinz_types::data::HeldTerminal {
            launch_settings: Default::default(),
            command: Default::default(),
            first_run: false,
            exit_status: Some(0),
            app: None,
        }),
        ..Default::default()
    }
}

fn states(snapshot: &SessionMigrationSnapshot) -> Vec<ending::TerminalState> {
    ending::classify_terminals(snapshot).into_values().collect()
}

#[test]
fn a_terminal_of_a_snapshot_that_was_only_prepared_is_judged_by_its_record_alone() {
    use ending::TerminalState::*;
    let mut snapshot = prepared_snapshot("op", vec![terminal_id(1)]);
    assert_eq!(states(&snapshot), [Uncertain]);
    snapshot.terminals = vec![(terminal_id(1), supervised_by(std::process::id()))];
    assert_eq!(states(&snapshot), [Alive]);
    snapshot.terminals = vec![(terminal_id(1), supervised_by(exited_pid()))];
    assert_eq!(states(&snapshot), [Dead]);
    snapshot.terminals = vec![(terminal_id(1), TerminalOwner::Held)];
    assert_eq!(states(&snapshot), [Held]);
    snapshot.terminals = vec![(terminal_id(1), TerminalOwner::Remote)];
    assert_eq!(states(&snapshot), [Uncertain]);
    snapshot.terminals = vec![(terminal_id(1), supervised_by(0))];
    assert_eq!(
        states(&snapshot),
        [Uncertain],
        "not a pid that can be asked about"
    );
}

#[test]
fn a_record_for_one_terminal_says_nothing_about_another() {
    use ending::TerminalState::*;
    let plugin = PaneId::Plugin(PluginId::new(7));
    let mut snapshot = prepared_snapshot("op", vec![terminal_id(1), plugin, terminal_id(2)]);
    snapshot.terminals = vec![(terminal_id(1), supervised_by(exited_pid()))];
    assert_eq!(states(&snapshot), [Dead, Uncertain]);
    // Named by nothing but the ownership, or by nothing but a slot.
    snapshot.ownership = vec![(terminal_id(3), MigrationOwnership::Adopting)];
    assert_eq!(states(&snapshot), [Dead, Uncertain, Uncertain]);

    let plugins_only = prepared_snapshot("op", vec![plugin]);
    assert_eq!(states(&plugins_only), []);
}

/// The pid of a supervisor is reused after a crash, and all of them after a reboot.
#[test]
fn a_reused_supervisor_pid_is_not_a_live_supervisor() {
    use ending::TerminalState::*;
    let pid = std::process::id();
    let current = yinz_process::liveness::incarnation(pid).unwrap();
    let mut earlier = current.clone();
    earlier.started -= 1;
    let mut snapshot = prepared_snapshot("op", vec![terminal_id(1)]);
    for (incarnation, expected) in [(current, Alive), (earlier, Dead)] {
        snapshot.terminals = vec![(
            terminal_id(1),
            TerminalOwner::Supervisor {
                pid,
                incarnation: Some(incarnation),
            },
        )];
        assert_eq!(states(&snapshot), [expected]);
    }
}

#[test]
fn a_payload_that_is_held_wins_over_the_supervisor_that_was_recorded() {
    use ending::TerminalState::*;
    let live = yinz_types::data::WarpedPane::default();
    let mut snapshot = released_snapshot(
        "op",
        vec![(terminal_id(1), held_payload()), (terminal_id(2), live)],
    );
    let pid = std::process::id();
    snapshot.terminals = vec![
        (terminal_id(1), supervised_by(pid)),
        (terminal_id(2), supervised_by(pid)),
    ];
    assert_eq!(states(&snapshot), [Held, Alive]);
    // Without one payload for each slot, nobody can say whose is held.
    snapshot.tabs[0].payload.tiled_panes.pop();
    assert_eq!(states(&snapshot), [Alive, Alive]);
    snapshot.terminals.clear();
    assert_eq!(states(&snapshot), [Uncertain, Uncertain]);
}

/// v0.1.3 and earlier saved where a supervisor listens and not who it is.
#[test]
fn a_supervisor_of_an_old_snapshot_is_judged_by_its_socket() {
    use ending::TerminalState::*;
    use std::os::unix::net::UnixListener;
    let root = tempfile::tempdir_in(yinz_test_support::synced_fixture_parent()).unwrap();
    let at = |name: &str| yinz_types::data::WarpedPane {
        control_socket: root.path().join(name),
        ..Default::default()
    };
    let _live = UnixListener::bind(root.path().join("live")).unwrap();
    drop(UnixListener::bind(root.path().join("dead")).unwrap());
    std::fs::write(root.path().join("file"), b"").unwrap();
    let remote = yinz_types::data::WarpedPane {
        remote: Some(yinz_types::data::RemotePaneHandoff {
            host: "elsewhere".into(),
            pane_token: "token".into(),
            received: 0,
            cmd: Default::default(),
        }),
        ..at("dead")
    };
    let snapshot = released_snapshot(
        "op",
        vec![
            (terminal_id(1), at("live")),
            (terminal_id(2), at("dead")),
            (terminal_id(3), at("missing")),
            (terminal_id(4), at("file")),
            (terminal_id(5), Default::default()),
            (terminal_id(6), remote),
            (terminal_id(7), held_payload()),
        ],
    );
    let mut old = serde_json::to_value(&snapshot).unwrap();
    assert!(old.as_object_mut().unwrap().remove("terminals").is_some());
    let old: SessionMigrationSnapshot = serde_json::from_value(old).unwrap();
    assert_eq!(
        states(&old),
        [Alive, Dead, Uncertain, Uncertain, Uncertain, Uncertain, Held]
    );
}

/// Without a recorded incarnation, whatever has the pid of a server now may be that server.
#[test]
fn a_server_whose_pid_another_process_has_is_dead() {
    let identity = yinz_types::session_update::ServerIdentity {
        server_pid: std::process::id(),
        server_instance: "server".into(),
    };
    let current = read_incarnation(&identity).unwrap();
    let mut earlier = current.clone();
    earlier.started -= 1;
    for (incarnation, dead) in [(None, false), (Some(current), false), (Some(earlier), true)] {
        let server = RecordedServer {
            identity: identity.clone(),
            incarnation,
        };
        assert_eq!(ensure_process_dead(&server).is_ok(), dead, "{server:?}");
    }
}

fn live_payload() -> yinz_types::data::WarpedPane {
    Default::default()
}

/// Every state that the terminals of a snapshot can be in, as the classification finds them.
fn classified() -> Vec<(&'static str, BTreeMap<PaneId, ending::TerminalState>)> {
    let supervised = |pids: &[u32]| {
        let panes = (1..).zip(pids);
        let mut snapshot = released_snapshot(
            "op",
            panes
                .clone()
                .map(|(id, _)| (terminal_id(id), live_payload()))
                .collect(),
        );
        snapshot.terminals = panes
            .map(|(id, pid)| (terminal_id(id), supervised_by(*pid)))
            .collect();
        snapshot
    };
    let (dead, alive) = (exited_pid(), std::process::id());
    let held = released_snapshot("op", vec![(terminal_id(1), held_payload())]);
    let mut held_and_dead = supervised(&[dead, dead]);
    held_and_dead.tabs[0].payload.tiled_panes[0] = held_payload();
    [
        ("none", prepared_snapshot("op", vec![])),
        ("held", held),
        ("dead", supervised(&[dead, dead])),
        ("held and dead", held_and_dead),
        ("one alive", supervised(&[dead, alive])),
        ("one uncertain", supervised(&[dead, 0])),
        (
            "prepared without a record",
            prepared_snapshot("op", vec![terminal_id(1)]),
        ),
    ]
    .into_iter()
    .map(|(name, snapshot)| (name, ending::classify_terminals(&snapshot)))
    .collect()
}

#[test]
fn transfer_ends_only_when_nothing_of_it_can_be_recovered() {
    use ending::{Ending::*, NameOwner, Remains, ServerState};
    const SERVERS: [ServerState; 5] = [
        ServerState::Absent,
        ServerState::Dead,
        ServerState::Private,
        ServerState::Public,
        ServerState::Uncertain,
    ];
    const NAMES: [NameOwner; 4] = [
        NameOwner::Free,
        NameOwner::Ours,
        NameOwner::Taken,
        NameOwner::Unclear,
    ];
    let mut rows = Vec::new();
    for terminals in classified() {
        for name in NAMES {
            for replayable in [true, false] {
                rows.push((terminals.clone(), name, replayable));
            }
        }
    }
    for ((label, terminals), name, replayable) in rows {
        let lost = matches!(label, "dead" | "held and dead");
        let protected = !lost && !matches!(label, "none" | "held");
        for source_restored in [true, false] {
            for recovery in SERVERS {
                for replacement in SERVERS {
                    let remains = Remains {
                        handoff_committed: false,
                        source_restored,
                        original: ServerState::Dead,
                        recovery,
                        replacement,
                        terminals: terminals.clone(),
                        name,
                        replayable,
                    };
                    let gone = matches!(recovery, ServerState::Absent | ServerState::Dead);
                    let expected = if protected || replacement == ServerState::Uncertain {
                        None
                    } else if source_restored {
                        gone.then_some(RestoredSessionEnded)
                    } else if !gone && recovery != ServerState::Private {
                        None
                    } else if lost {
                        Some(ProgramsEnded)
                    } else if name == NameOwner::Taken {
                        Some(NameTaken)
                    } else if !replayable {
                        Some(NotReplayable)
                    } else {
                        None
                    };
                    assert_eq!(remains.ending(), expected, "{label}: {remains:?}");
                    for original in SERVERS {
                        if original != ServerState::Dead {
                            let alive = Remains {
                                original,
                                ..remains.clone()
                            };
                            assert_eq!(alive.ending(), None, "{alive:?}");
                        }
                    }
                    let committed = Remains {
                        handoff_committed: true,
                        ..remains
                    };
                    assert_eq!(committed.ending(), None);
                }
            }
        }
    }
}

fn identity(pid: u32, instance: &str) -> yinz_types::session_update::ServerIdentity {
    yinz_types::session_update::ServerIdentity {
        server_pid: pid,
        server_instance: instance.into(),
    }
}

fn inventory_of(pid: u32, instance: &str) -> Inventory {
    Inventory {
        server_pid: pid,
        server_instance: instance.into(),
        ..preparation_tests::source_inventory("/yinz".into())
    }
}

/// An interrupted transfer in private directories. Its source is dead.
struct Interrupted {
    root: tempfile::TempDir,
    paths: yinz_runtime::RuntimePaths,
    staged: preparation_tests::StagedInstallation,
    store: Store,
}

impl Interrupted {
    /// The release is published here, and `snapshot` is what the source left.
    fn new(snapshot: impl FnOnce(&str) -> SessionMigrationSnapshot) -> Self {
        let root = tempfile::tempdir_in(yinz_test_support::synced_fixture_parent()).unwrap();
        let paths = preparation_tests::isolated_paths(root.path());
        yinz_runtime::shared::ensure_secure_dir(paths.socket_dir()).unwrap();
        std::fs::create_dir_all(paths.session_info_dir()).unwrap();
        let operation = uuid::Uuid::new_v4().to_string();
        let staged = preparation_tests::StagedInstallation::new(root.path(), &operation);
        update::transaction::Transaction::open(&staged.executable, &staged.data_dir, &operation)
            .unwrap()
            .publish()
            .unwrap();
        let mut store = Store::open(
            &paths.socket_dir().join("session"),
            paths.data_dir(),
            &operation,
        )
        .unwrap();
        store.journal.source = Some(inventory_of(exited_pid(), "source"));
        store.journal.participants = vec![Participant {
            installation: Installation {
                host: "host".into(),
                executable: staged.executable.clone(),
                data_dir: staged.data_dir.clone(),
                running_version: "1.0.0".into(),
                installed_version: "1.0.0".into(),
                target: "target".into(),
                capabilities: capabilities(),
            },
            route: Route::Server,
            state: ParticipantState::Published,
        }];
        journal::atomic_json(&store.journal.snapshot, &snapshot(&operation)).unwrap();
        store.phase(Phase::Transfer).unwrap();
        Self {
            root,
            paths,
            staged,
            store,
        }
    }

    /// The programs of the session died with its source.
    fn dead() -> Self {
        Self::new(|operation| {
            let mut snapshot = released_snapshot(operation, vec![(terminal_id(1), live_payload())]);
            snapshot.terminals = vec![(terminal_id(1), supervised_by(exited_pid()))];
            snapshot
        })
    }

    fn operation(&self) -> String {
        self.store.journal.operation.clone()
    }

    fn socket(&self, name: &str) -> PathBuf {
        self.store.journal.source_socket.with_file_name(name)
    }

    fn folder(&self, name: &str) -> PathBuf {
        self.paths.session_info_dir().join(name)
    }

    fn save_layout(&self, name: &str, layout: &str) {
        std::fs::create_dir_all(self.folder(name)).unwrap();
        std::fs::write(self.folder(name).join("session-layout.kdl"), layout).unwrap();
    }

    fn layout(&self, name: &str) -> Option<String> {
        std::fs::read_to_string(self.folder(name).join("session-layout.kdl")).ok()
    }

    fn status(&self) -> update::transaction::Status {
        self.staged.status(&self.operation()).unwrap()
    }

    /// Leaves a store of nothing, so that the update is free for another coordinator.
    fn take_store(&mut self) -> Store {
        let unrelated = uuid::Uuid::new_v4().to_string();
        let placeholder = Store::open(
            &self.root.path().join(&unrelated),
            self.root.path(),
            &unrelated,
        )
        .unwrap();
        std::mem::replace(&mut self.store, placeholder)
    }

    /// Recovers once. The store is opened again for what follows.
    fn recover(&mut self) -> Result<()> {
        let (socket, operation) = (self.socket("session"), self.operation());
        let store = self.take_store();
        let result = run_store(&self.paths, store).map(|_| ());
        self.store = Store::open(&socket, self.paths.data_dir(), &operation).unwrap();
        result
    }

    fn assert_ended(&self) {
        assert_eq!(self.store.journal.phase, Phase::Failed);
        assert_ne!(self.status(), update::transaction::Status::Published);
        assert_ne!(
            std::fs::read(&self.staged.executable).unwrap(),
            b"new binary"
        );
        assert!(!self.store.journal.snapshot.exists());
    }

    /// The programs may still run, so the snapshot that names them is kept. The recovery puts the
    /// previous installation back before it starts a server from it, which cannot start here.
    fn assert_kept(&self) {
        assert_eq!(self.store.journal.phase, Phase::RecoveryRequired);
        assert!(self.store.journal.snapshot.exists());
    }

    fn assert_blocked(&self) {
        assert_eq!(self.store.journal.phase, Phase::RecoveryRequired);
        assert_eq!(self.status(), update::transaction::Status::Published);
        assert!(self.store.journal.snapshot.exists());
        assert!(self.store.journal.left_behind.is_empty());
    }
}

/// A participant on another host that nobody can ask any more.
fn unreachable_client(state: ParticipantState) -> Participant {
    let remote = preparation_tests::ssh_participant("op", state);
    Participant {
        installation: Installation {
            host: "client-host".into(),
            ..remote.installation
        },
        route: Route::Client(ClientId::new(1)),
        ..remote
    }
}

#[test]
fn dead_transfer_ends_without_the_installations_of_other_hosts() {
    for remote in [
        unreachable_client(ParticipantState::Published),
        unreachable_client(ParticipantState::Publishing),
        preparation_tests::ssh_participant("op", ParticipantState::Published),
        preparation_tests::ssh_participant("op", ParticipantState::Publishing),
    ] {
        let mut transfer = Interrupted::dead();
        let configuration =
            preparation_tests::stub_ssh(transfer.root.path(), "echo unreachable >&2; exit 255");
        let journal = &mut transfer.store.journal;
        journal.source.as_mut().unwrap().configuration = configuration;
        journal.participants.push(remote.clone());
        transfer.store.save().unwrap();
        transfer.recover().unwrap();
        transfer.assert_ended();
        let journal = &transfer.store.journal;
        assert_eq!(journal.participants.len(), 1);
        assert_eq!(journal.left_behind.len(), 1);
        assert_eq!(journal.left_behind[0].state, remote.state);
        let expected = format!(
            "The installation /client/yinz on {} can still have the release",
            remote.place()
        );
        assert!(
            journal.errors.iter().any(|error| error.contains(&expected)),
            "{:?}",
            journal.errors
        );
        let reason = journal.failed_update_reason().unwrap();
        assert!(
            reason.contains("programs of session session had ended"),
            "{reason}"
        );
        // Nothing keeps another kind of update from starting.
        let (socket, data) = (transfer.socket("session"), transfer.paths.data_dir());
        let next = uuid::Uuid::new_v4().to_string();
        drop(transfer.store);
        let store = Store::open_with_source(&socket, data, &next, true).unwrap();
        assert_eq!(store.journal.operation, next);
    }
}

#[test]
fn dead_transfer_stays_open_for_an_installation_of_this_host_that_cannot_be_rolled_back() {
    let mut transfer = Interrupted::dead();
    let record = transfer
        .staged
        .executable
        .with_file_name(".yinz.yinz-update.json");
    let kept = std::fs::read(&record).unwrap();
    std::fs::write(&record, "invalid").unwrap();
    let error = format!("{:#}", transfer.recover().unwrap_err());
    assert!(
        error.contains("on this host still require recovery"),
        "{error}"
    );
    std::fs::write(&record, kept).unwrap();
    transfer.assert_blocked();
    // Nothing else kept it open.
    transfer.recover().unwrap();
    transfer.assert_ended();
}

/// Its process can hold terminals, and nothing tells which one it is.
#[test]
fn replacement_whose_process_was_not_recorded_is_not_taken_for_ended() {
    let mut transfer = Interrupted::dead();
    transfer.store.journal.replacement = Some(inventory_of(exited_pid(), "replacement"));
    transfer.store.save().unwrap();
    transfer.recover().unwrap_err();
    transfer.assert_kept();
}

#[test]
fn recovery_that_waits_for_a_taken_name_says_what_to_do_about_it() {
    let mut transfer = Interrupted::new(|operation| {
        let mut snapshot = released_snapshot(operation, vec![(terminal_id(1), live_payload())]);
        snapshot.terminals = vec![(terminal_id(1), supervised_by(std::process::id()))];
        snapshot
    });
    let note = "Another session is now called session";
    let error = format!("{:#}", transfer.recover().unwrap_err());
    assert!(!error.contains(note), "{error}");
    transfer.assert_kept();

    let socket = transfer.socket("session");
    let _claimed = yinz_ipc::session_ownership::SessionOwnership::acquire(&socket)
        .unwrap()
        .unwrap();
    let _server = preparation_tests::Server::new(
        socket,
        inventory_of(1, "another session"),
        preparation_tests::UNSETTLED,
    );
    let error = format!("{:#}", transfer.recover().unwrap_err());
    assert!(error.contains(note), "{error}");
    transfer.assert_kept();
}

/// A restored session whose client could not be reached for its rollback.
fn restored(server_pid: u32) -> Interrupted {
    let mut transfer = Interrupted::dead();
    let journal = &mut transfer.store.journal;
    journal.source_restored = true;
    journal.recovery_source_identity = Some(identity(server_pid, "restored"));
    journal
        .errors
        .push(format!("{}no space left", journal::HANDOFF_FAILED));
    journal
        .participants
        .push(unreachable_client(ParticipantState::Published));
    transfer.store.phase(Phase::RecoveryRequired).unwrap();
    transfer
}

#[test]
fn update_whose_restored_session_has_ended_does_not_wait_for_its_client() {
    let mut transfer = restored(exited_pid());
    transfer.recover().unwrap();
    transfer.assert_ended();
    let journal = &transfer.store.journal;
    assert_eq!(journal.left_behind.len(), 1);
    let lines = crate::live_update::outcome_lines("session", journal, "outcome");
    let line = |text: &str| {
        lines
            .iter()
            .position(|line| line.contains(text))
            .unwrap_or_else(|| panic!("no {text:?} in {lines:?}"))
    };
    let failure = line("Update failed: Handoff failed: no space left");
    let programs = line("`yinz pty-host list`");
    assert!(failure < programs);
    assert!(lines[programs].contains("`yinz pty-host adopt ID`"));
    assert!(lines[programs].contains("`yinz kill-session session` would end them"));
}

#[test]
fn restored_session_that_cannot_be_reached_is_not_taken_for_ended() {
    let mut transfer = restored(std::process::id());
    let error = format!("{:#}", transfer.recover().unwrap_err());
    assert!(error.contains("already resumed input"), "{error}");
    transfer.assert_blocked();
    assert_eq!(transfer.store.journal.participants.len(), 2);
}

#[test]
fn saved_layout_of_a_dead_transfer_returns_to_the_name_of_its_session() {
    for (private, others) in [
        (".retired-", vec![]),
        // Without a layout, a folder only says that some server crashed.
        (".retired-", vec!["session"]),
        (".update-", vec![]),
    ] {
        let mut transfer = Interrupted::dead();
        let operation = transfer.operation();
        let private = format!("{private}{operation}");
        transfer.save_layout(&private, "saved");
        for other in others {
            std::fs::create_dir_all(transfer.folder(other)).unwrap();
            std::fs::write(transfer.folder(other).join("recovery-run"), "run").unwrap();
        }
        let rollback = format!(".rollback-{operation}");
        std::fs::create_dir_all(transfer.folder(&rollback)).unwrap();
        transfer.recover().unwrap();
        transfer.assert_ended();
        assert_eq!(transfer.layout("session").as_deref(), Some("saved"));
        let left: Vec<_> = std::fs::read_dir(transfer.paths.session_info_dir())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(left, ["session"]);
        let reason = transfer.store.journal.failed_update_reason().unwrap();
        assert!(
            reason.contains("`yinz attach session` resurrects"),
            "{reason}"
        );
    }
}

#[test]
fn saved_layout_of_a_dead_transfer_is_kept_where_it_is_if_its_name_is_in_use() {
    for saved in [true, false] {
        let mut transfer = Interrupted::dead();
        let private = format!(".retired-{}", transfer.operation());
        transfer.save_layout(&private, "old");
        // Another session of the name runs, or has run and left its own layout.
        let claim = (!saved).then(|| {
            yinz_ipc::session_ownership::SessionOwnership::acquire(&transfer.socket("session"))
                .unwrap()
                .unwrap()
        });
        if saved {
            transfer.save_layout("session", "new");
        }
        transfer.recover().unwrap();
        transfer.assert_ended();
        assert_eq!(transfer.layout(&private).as_deref(), Some("old"));
        assert_eq!(
            transfer.layout("session").as_deref(),
            saved.then_some("new")
        );
        let reason = transfer.store.journal.failed_update_reason().unwrap();
        assert!(
            reason.contains(&format!("`yinz attach {private}`")),
            "{reason}"
        );
        yinz_session::sessions::validate_session_name(&private).unwrap();
        drop(claim);
    }
}

#[test]
fn owner_of_a_session_name_is_told_apart_without_changing_anything() {
    use ending::{name_owner, NameOwner};
    use preparation_tests::{Server, UNSETTLED};
    use yinz_ipc::session_ownership::SessionOwnership;
    let mut transfer = Interrupted::dead();
    transfer.store.journal.replacement_identity = Some(identity(1, "replacement"));
    transfer.store.journal.recovery_source_identity = Some(identity(1, "recovery"));
    let socket = transfer.socket("session");
    let owner = || name_owner(&transfer.store);
    let claim = || SessionOwnership::acquire(&socket).unwrap();

    assert_eq!(owner(), NameOwner::Free);
    assert!(!socket.exists());
    let starting = claim().unwrap();
    assert_eq!(owner(), NameOwner::Unclear);
    drop(starting);

    let inode = || {
        use std::os::unix::fs::MetadataExt;
        std::fs::symlink_metadata(&socket).unwrap().ino()
    };
    let source = transfer.store.journal.source.clone().unwrap();
    for (inventory, expected) in [
        (source, NameOwner::Ours),
        (inventory_of(1, "replacement"), NameOwner::Ours),
        (inventory_of(1, "recovery"), NameOwner::Ours),
        (inventory_of(1, "another session"), NameOwner::Taken),
    ] {
        let claimed = claim().unwrap();
        let server = Server::new(socket.clone(), inventory, UNSETTLED);
        let bound = inode();
        assert_eq!(owner(), expected);
        assert_eq!(inode(), bound);
        assert!(claim().is_none());
        drop(claimed);
        if expected == NameOwner::Taken {
            assert_eq!(owner(), NameOwner::Unclear, "a server without a claim");
        }
        drop(server);
        assert!(!socket.exists());
    }

    // Too old to know the question.
    let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    let bound = inode();
    let claimed = claim().unwrap();
    let done = std::sync::atomic::AtomicBool::new(false);
    std::thread::scope(|scope| {
        let (done, listener) = (&done, &listener);
        scope.spawn(move || {
            while !done.load(std::sync::atomic::Ordering::Acquire) {
                drop(listener.accept().unwrap());
            }
        });
        let found = owner();
        done.store(true, std::sync::atomic::Ordering::Release);
        std::os::unix::net::UnixStream::connect(&socket).unwrap();
        assert_eq!(found, NameOwner::Taken);
    });
    drop((claimed, listener));
    assert_eq!(owner(), NameOwner::Free, "a stale socket");
    assert_eq!(inode(), bound);
    assert!(claim().is_some());
}

#[test]
#[ignore = "subprocess fixture of the test that stops a server"]
fn stoppable_server_worker() {
    let socket = PathBuf::from(std::env::var_os("YINZ_TEST_STOPPABLE").unwrap());
    let _server = preparation_tests::Server::new(
        socket,
        inventory_of(std::process::id(), "stoppable"),
        preparation_tests::UNSETTLED,
    );
    // Its parent stops it. If that fails, it still ends.
    std::thread::sleep(Duration::from_secs(120));
}

#[test]
fn server_is_stopped_only_as_the_process_that_was_recorded() {
    use ending::{forget_private_name, stop_server, Layout};
    let transfer = Interrupted::dead();
    let operation = transfer.operation();
    let private = format!(".rollback-{operation}");
    let socket = transfer.socket(&private);
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "live_update::coordinator::cold_recovery_tests::stoppable_server_worker",
            "--ignored",
        ])
        .env("YINZ_TEST_STOPPABLE", &socket)
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let pid = child.id();
    let deadline = Instant::now() + yinz_test_support::default_timeout();
    let connect = || loop {
        // The process has nothing else to tell that it listens.
        match Connection::connect(&socket) {
            Ok(connection) => break connection,
            Err(error) => assert!(Instant::now() < deadline, "{error:#}"),
        }
        std::thread::park_timeout(Duration::from_millis(10));
    };
    let mut connection = connect();
    let server = RecordedServer {
        identity: identity(pid, "stoppable"),
        incarnation: Some(yinz_process::liveness::incarnation(pid).unwrap()),
    };
    let mut earlier = server.clone();
    earlier.incarnation.as_mut().unwrap().started -= 1;
    let mut other = server.clone();
    other.identity.server_instance = "another".into();
    for wrong in [earlier, other] {
        stop_server(&mut connection, &operation, &wrong).unwrap_err();
    }
    let gone = transfer.socket("gone");
    let ended = preparation_tests::Server::new(
        gone.clone(),
        inventory_of(pid, "stoppable"),
        preparation_tests::UNSETTLED,
    );
    let mut broken = Connection::connect(&gone).unwrap();
    broken.kill().unwrap();
    ended.killed.wait_until(
        "the connection to end",
        yinz_test_support::default_timeout(),
        |killed| killed.then_some(()),
    );
    stop_server(&mut broken, &operation, &server).unwrap_err();
    assert!(child.try_wait().unwrap().is_none(), "it was signalled");

    let own = RecordedServer {
        identity: identity(std::process::id(), "stoppable"),
        incarnation: None,
    };
    let error = stop_server(&mut connection, &operation, &own).unwrap_err();
    assert!(error.to_string().contains("itself"), "{error:#}");

    // While it lives, nothing of it is removed.
    std::fs::create_dir_all(transfer.folder(&private)).unwrap();
    let forget = |name: &str| {
        forget_private_name(&transfer.paths, &transfer.store.journal, name, Layout::Keep)
    };
    forget(&private);
    assert!(socket.exists() && transfer.folder(&private).exists());

    stop_server(&mut connection, &operation, &server).unwrap();
    assert!(!child.wait().unwrap().success());
    let claimed = yinz_ipc::session_ownership::SessionOwnership::acquire(&socket)
        .unwrap()
        .unwrap();
    forget(&private);
    assert!(socket.exists() && transfer.folder(&private).exists());
    drop(claimed);
    let public = std::os::unix::net::UnixListener::bind(transfer.socket("session")).unwrap();
    transfer.save_layout("session", "saved");
    forget(&private);
    assert!(!socket.exists() && !transfer.folder(&private).exists());
    assert!(transfer.socket("session").exists() && transfer.folder("session").exists());
    drop(public);
}

#[test]
fn advice_about_a_taken_name_keeps_the_user_from_ending_the_programs() {
    for (name, argument) in [("work", "work"), ("my work", "'my work'")] {
        let note = ending::name_taken_note(name);
        let position = |text: String| {
            note.find(&text)
                .unwrap_or_else(|| panic!("no {text:?} in {note:?}"))
        };
        let rename = position(format!(
            "`yinz --session {argument} action rename-session NEW_NAME`"
        ));
        let recover = position(format!("`yinz update --recover --session {argument}`"));
        let warning = position(format!(
            "do not run `yinz kill-session {argument}` or `yinz kill-session NEW_NAME`"
        ));
        let adopt = position("`yinz pty-host adopt ID` takes over".into());
        assert!(rename < recover && recover < warning && warning < adopt);
        assert!(!note.contains("quit"), "{note}");
    }
}

/// The replacement took the session over and died, so only its installations are left to commit.
fn retired(script: &str) -> Interrupted {
    let mut transfer = Interrupted::dead();
    let log = transfer.root.path().join("asked");
    let configuration = preparation_tests::stub_ssh(
        transfer.root.path(),
        &format!(
            "case $command in *rm*) ;; *) echo \"${{command%% *}} $(cat)\" >> '{}';; esac\n{script}",
            log.display()
        ),
    );
    let journal = &mut transfer.store.journal;
    journal.source.as_mut().unwrap().configuration = configuration;
    journal.replacement_identity = Some(identity(exited_pid(), "replacement"));
    journal.handoff_committed = true;
    transfer.store.save().unwrap();
    transfer
}

const ANSWERS: &str = "case $command in *rm*) ;; *) echo '{\"Ok\":\"committed\"}';; esac";
const UNREACHABLE: &str = "echo unreachable >&2; exit 255";

impl Interrupted {
    /// An SSH host whose temporary helper is still there. Returns its directory.
    fn add_ssh_host(&mut self, state: ParticipantState) -> PathBuf {
        let remote = preparation_tests::ssh_participant(&self.operation(), state);
        let journal::Route::Remote { directory, .. } = &remote.route else {
            unreachable!()
        };
        let directory = directory.clone();
        self.store.journal.participants.push(remote);
        self.add_helper(&directory);
        directory
    }

    fn add_helper(&mut self, directory: &Path) {
        self.store
            .journal
            .remote_helpers
            .push(journal::RemoteHelper {
                host: preparation_tests::SSH_HOST.into(),
                directory: directory.into(),
                cleaned: false,
            });
        self.store.save().unwrap();
    }

    fn assert_committed(&self) {
        assert_eq!(self.store.journal.phase, Phase::Complete);
        assert_eq!(self.status(), update::transaction::Status::Committed);
        assert!(self.store.journal.left_behind.is_empty());
    }

    fn errors_naming(&self, texts: &[&str]) -> usize {
        let errors = self.store.journal.errors.iter();
        errors
            .filter(|error| texts.iter().all(|text| error.contains(text)))
            .count()
    }

    fn due(&self) -> Vec<String> {
        crate::live_update::installations_due(self.paths.data_dir(), &self.socket("session"))
            .unwrap()
    }
}

#[test]
fn client_installation_on_this_host_is_committed_without_its_client() {
    let mut transfer = retired(UNREACHABLE);
    let operation = transfer.operation();
    let root = transfer.root.path().join("client");
    std::fs::create_dir(&root).unwrap();
    let client = preparation_tests::StagedInstallation::new(&root, &operation);
    update::transaction::Transaction::open(&client.executable, &client.data_dir, &operation)
        .unwrap()
        .publish()
        .unwrap();
    let mut participant = unreachable_client(ParticipantState::Published);
    participant.installation.host = "host".into();
    participant.installation.executable = client.executable.clone();
    participant.installation.data_dir = client.data_dir.clone();
    transfer.store.journal.participants.push(participant);
    transfer.store.save().unwrap();

    // What cannot be settled on this very host still keeps the update open.
    let record = client.executable.with_file_name(".yinz.yinz-update.json");
    let published = std::fs::read(&record).unwrap();
    std::fs::write(&record, "invalid").unwrap();
    transfer.recover().unwrap_err();
    assert_ne!(transfer.store.journal.phase, Phase::Complete);
    assert!(transfer.store.journal.commit_pending.is_empty());

    std::fs::write(&record, published).unwrap();
    transfer.recover().unwrap();
    transfer.assert_committed();
    assert_eq!(
        client.status(&operation),
        Some(update::transaction::Status::Committed)
    );
    assert!(transfer.due().is_empty());
}

#[test]
fn ssh_host_that_answers_is_committed_without_the_session() {
    let mut transfer = retired(ANSWERS);
    transfer.add_ssh_host(ParticipantState::Published);
    transfer.recover().unwrap();
    transfer.assert_committed();
    let journal = &transfer.store.journal;
    assert!(journal.commit_pending.is_empty());
    assert_eq!(journal.participants[1].state, ParticipantState::Committed);
    assert!(journal.remote_helpers[0].cleaned);
    let asked = preparation_tests::asked_over_ssh(&transfer.root.path().join("asked"));
    assert!(
        matches!(&asked[..], [(_, ParticipantRequest::Commit { operation })]
            if *operation == transfer.operation()),
        "{asked:?}"
    );
    assert!(transfer.due().is_empty());
}

/// It answers, and has lost the helper with its temporary directory.
#[test]
fn ssh_host_that_lost_its_helper_accepts_the_update_later() {
    let mut transfer = retired("echo 'not found' >&2; exit 127");
    transfer.add_ssh_host(ParticipantState::Published);
    transfer.store.journal.remote_helpers[0].cleaned = true;
    transfer.store.save().unwrap();
    transfer.recover().unwrap();
    transfer.assert_committed();
    assert_eq!(transfer.store.journal.commit_pending.len(), 1);
    assert_eq!(transfer.due().len(), 2);
}

#[test]
fn unreachable_hosts_do_not_keep_a_committed_update_open() {
    let mut transfer = retired(UNREACHABLE);
    let directory = transfer.add_ssh_host(ParticipantState::Published);
    let directory = directory.to_str().unwrap();
    transfer
        .store
        .journal
        .participants
        .push(unreachable_client(ParticipantState::Published));
    transfer.store.save().unwrap();
    transfer.recover().unwrap();
    transfer.assert_committed();
    let operation = transfer.operation();
    let journal = &transfer.store.journal;
    assert_eq!(journal.participants.len(), 1);
    assert_eq!(journal.commit_pending.len(), 2);
    assert!(!journal.remote_helpers[0].cleaned);
    let host = "SSH host elsewhere";
    assert_eq!(transfer.errors_naming(&["/client/yinz", host]), 1);
    assert_eq!(transfer.errors_naming(&[directory, host]), 1);
    assert_eq!(transfer.errors_naming(&["/client/yinz on client-host"]), 1);

    // What is left to do is told on every later run, in full.
    let command = format!(
        "'/client/yinz' --data-dir '/client/data' update --recover --committed {operation}"
    );
    let due = transfer.due();
    assert_eq!(due.len(), 3, "{due:?}");
    assert!(
        due[0].contains(&command) && due[0].contains(host),
        "{due:?}"
    );
    assert!(
        due[1].contains(&command) && due[1].contains("client-host in /client/data/.update-host-id"),
        "{due:?}"
    );
    let recover_again = |transfer: &mut Interrupted| {
        let socket = transfer.socket("session");
        drop(transfer.take_store());
        crate::live_update::recover_session(&transfer.paths, "session", None).unwrap();
        transfer.store = Store::open(&socket, transfer.paths.data_dir(), &operation).unwrap();
        assert_eq!(transfer.store.journal.operation, operation);
        transfer.assert_committed();
    };
    let errors = transfer.store.journal.errors.clone();
    recover_again(&mut transfer);
    assert_eq!(transfer.store.journal.errors, errors);
    assert!(!transfer.store.journal.remote_helpers[0].cleaned);
    // The host is back.
    preparation_tests::stub_ssh(transfer.root.path(), ANSWERS);
    recover_again(&mut transfer);
    assert!(transfer.store.journal.remote_helpers[0].cleaned);
    assert_eq!(transfer.due(), due);
}

#[test]
fn committed_ssh_host_can_be_offline_for_the_rest_of_the_update() {
    let mut transfer = retired(UNREACHABLE);
    let directory = transfer.add_ssh_host(ParticipantState::Committed);
    transfer.recover().unwrap();
    transfer.assert_committed();
    assert!(transfer.store.journal.commit_pending.is_empty());
    assert_eq!(transfer.errors_naming(&[directory.to_str().unwrap()]), 1);
    assert!(transfer.due().is_empty());
}

#[test]
fn helper_that_cannot_be_removed_does_not_keep_the_next_one() {
    let mut transfer = retired("case $command in *.*.1*) echo no >&2; exit 1;; esac");
    let first = transfer.add_ssh_host(ParticipantState::Committed);
    let second = first.with_extension("2");
    transfer.add_helper(&second);
    transfer.recover().unwrap();
    transfer.assert_committed();
    let helpers = &transfer.store.journal.remote_helpers;
    assert_eq!(
        helpers
            .iter()
            .map(|helper| helper.cleaned)
            .collect::<Vec<_>>(),
        [false, true]
    );
}

#[test]
fn live_replacement_still_blocks_a_retired_update() {
    let mut transfer = retired(ANSWERS);
    transfer.add_ssh_host(ParticipantState::Published);
    transfer.store.journal.replacement_identity = Some(identity(std::process::id(), "replacement"));
    transfer.store.save().unwrap();
    transfer.recover().unwrap_err();
    assert_ne!(transfer.store.journal.phase, Phase::Complete);
    assert_eq!(transfer.status(), update::transaction::Status::Published);
    assert!(transfer.store.journal.commit_pending.is_empty());
}

/// Later updates of the session are the ones that recovery opens.
#[test]
fn later_update_does_not_hide_what_an_earlier_one_is_owed() {
    let mut transfer = retired(UNREACHABLE);
    transfer.add_ssh_host(ParticipantState::Published);
    transfer.recover().unwrap();
    let socket = transfer.socket("session");
    let data = transfer.paths.data_dir().to_owned();
    let accept = format!("--committed {}", transfer.operation());
    drop(transfer.take_store());
    // It runs, unlike the content that the fixture publishes.
    std::fs::remove_file(&transfer.staged.executable).unwrap();
    yinz_test_support::write_warm_script(
        &transfer.staged.executable,
        "#!/bin/sh\necho 'yinz 1.0.0'\n",
    );
    let due = || crate::live_update::installations_due(&data, &socket).unwrap();
    let recover = || crate::live_update::recover_session(&transfer.paths, "session", None);
    let next = || Store::open(&socket, &data, &uuid::Uuid::new_v4().to_string()).unwrap();

    // The server already has this release, so nobody is staged.
    let mut store = next();
    let source = transfer.staged.inventory();
    let server = preparation_tests::Server::new(
        socket.clone(),
        source.clone(),
        preparation_tests::UPDATABLE,
    );
    let mut connection = Connection::connect(&socket).unwrap();
    let release = update::Release {
        channel: Default::default(),
        tag_name: "1.0.0".into(),
        assets: vec![],
        source: None,
    };
    execute_release(
        &transfer.paths,
        &mut store,
        &mut connection,
        source,
        release,
    )
    .unwrap();
    assert_eq!(store.journal.phase, Phase::Complete);
    assert!(!store.journal.handoff_committed);
    drop((store, connection, server));
    recover().unwrap();
    assert!(due()[0].contains(&accept), "{:?}", due());

    // This one stopped before it knew the session, and its recovery fails too.
    drop(next());
    recover().unwrap_err();
    assert!(due()[0].contains(&accept), "{:?}", due());

    // Failed updates are owed something as well, unless their release never arrived.
    let mut store = next();
    let undo = format!("--rolled-back {}", store.journal.operation);
    store.journal.left_behind = vec![unreachable_client(ParticipantState::Published)];
    store.phase(Phase::Failed).unwrap();
    drop(store);
    let mut store = next();
    let unpublished = store.journal.operation.clone();
    store.journal.left_behind = vec![unreachable_client(ParticipantState::Prepared)];
    store.phase(Phase::Failed).unwrap();
    drop(store);
    let due = due();
    assert_eq!(due.len(), 3, "{due:?}");
    assert!(due.iter().any(|line| line.contains(&accept)));
    assert!(due.iter().any(|line| line.contains(&undo)));
    assert!(!due.iter().any(|line| line.contains(&unpublished)));
}

#[test]
fn pending_commits_are_absent_from_old_journals_and_survive_a_save() {
    let root = tempfile::tempdir_in(yinz_test_support::synced_fixture_parent()).unwrap();
    let operation = uuid::Uuid::new_v4().to_string();
    let mut store = Store::open(&root.path().join("session"), root.path(), &operation).unwrap();
    let mut old = serde_json::to_value(&store.journal).unwrap();
    assert!(old
        .as_object_mut()
        .unwrap()
        .remove("commit_pending")
        .is_none());
    let old: Journal = serde_json::from_value(old).unwrap();
    assert!(old.commit_pending.is_empty());
    store
        .journal
        .commit_pending
        .push(preparation_tests::ssh_participant(
            &operation,
            ParticipantState::Published,
        ));
    let saved = serde_json::to_value(&store.journal).unwrap();
    let saved: Journal = serde_json::from_value(saved).unwrap();
    assert_eq!(saved.commit_pending.len(), 1);
}
