use super::*;
use std::{path::Path, process::Command};

#[test]
fn launch_transaction_legacy_request_digests_are_stable() {
    let request = LaunchRequest {
        placement: AgentPlacement::NewTab(None),
        spec: yinz_types::agent::AgentSpawnSpec {
            kind: Some("codex".into()),
            ..Default::default()
        },
        cwd: Some("/work".into()),
        project: None,
        remote_host: None,
        new_project: None,
        metadata: Default::default(),
    };
    assert_eq!(
        request.digest().unwrap(),
        "df864e8be86b101adb93fa26ea84c47cb76ee3425984832f2c8a70c689218a7d"
    );
    assert_eq!(
        request.web_digest().unwrap(),
        "139b0a5255aa002a849f4449e7529891602ab72e88401234cb6cd96fb59a4277"
    );
}

#[test]
fn launch_transaction_pane_metadata_is_bound_and_validated_before_intent() {
    let mut request = LaunchRequest {
        placement: AgentPlacement::NewTab(None),
        spec: Default::default(),
        cwd: Some("/work".into()),
        project: None,
        remote_host: None,
        new_project: None,
        metadata: Default::default(),
    };
    let untagged = request.digest().unwrap();
    request.metadata.insert(
        "yinz.lifecycle.worker".into(),
        serde_json::json!({"role": "implement"}),
    );
    assert_ne!(request.digest().unwrap(), untagged);
    assert!(request.validate_metadata().is_ok());
    // Object key order is not part of an entry's meaning; its values are.
    let digest_of = |value: &str| {
        let mut tagged = request.clone();
        tagged.metadata.insert(
            "order".into(),
            serde_json::from_str(value).expect("metadata JSON"),
        );
        (tagged.digest().unwrap(), tagged.web_digest().unwrap())
    };
    assert_eq!(
        digest_of(r#"{"a":1,"b":{"c":[{"d":2,"e":3}]}}"#),
        digest_of(r#"{"b":{"c":[{"e":3,"d":2}]},"a":1}"#)
    );
    assert_ne!(digest_of(r#"{"a":1,"b":2}"#), digest_of(r#"{"a":2,"b":1}"#));

    let directory = tempfile::tempdir().unwrap();
    let data = DataAccess::sqlite(directory.path());
    let senders = ThreadSenders {
        context: Some(crate::test_env::test_context()),
        ..Default::default()
    };
    let id = format!("{}.metadata", server_instance());
    for (key, value, message) in [
        ("", serde_json::json!(1), "keys must not be empty"),
        (
            "big",
            serde_json::json!("x".repeat(yinz_types::data::MAX_PANE_METADATA_BYTES)),
            "exceeds 64 KiB",
        ),
    ] {
        let mut invalid = request.clone();
        invalid.metadata = [(key.to_owned(), value)].into();
        let response = launch(
            id.clone(),
            invalid,
            crate::ClientId::new(1),
            &senders,
            &data,
        );
        assert!(
            response
                .message
                .as_deref()
                .unwrap_or_default()
                .contains(message),
            "{response:?}"
        );
        let receipt = response.launch.unwrap();
        assert_eq!(receipt.outcome, LaunchOutcome::Rejected);
        assert_eq!(receipt.reason, Some(LaunchReason::InvalidRequest));
    }
    let journal = Journal::new(&data, &senders, &id).unwrap();
    journal.ensure().unwrap();
    assert!(journal.read().unwrap().is_none());
    assert!(senders.launches.operations.lock().unwrap().is_empty());
}

#[test]
fn launch_transaction_journal_scopes_and_guards_the_authors_revision() {
    let directory = tempfile::tempdir().unwrap();
    let data = DataAccess::sqlite(directory.path());
    let senders = ThreadSenders {
        context: Some(crate::test_env::test_context()),
        ..Default::default()
    };
    let journal = Journal::new(&data, &senders, "test").unwrap();
    journal.ensure().unwrap();
    let receipt = fresh("test", "digest".into());
    let mut revision = REV_ABSENT;
    journal.write(&receipt, &mut revision).unwrap();
    let (read, read_revision) = journal.read().unwrap().unwrap();
    assert_eq!(read, receipt);
    assert_eq!(revision, read_revision);
    let mut stale = REV_ABSENT;
    assert!(journal.write(&receipt, &mut stale).is_err());
    assert_eq!(journal.read().unwrap().unwrap().0, receipt);
}

#[test]
fn launch_transaction_unknown_observation_has_no_side_effects_or_exec_permission() {
    let directory = tempfile::tempdir().unwrap();
    let data = DataAccess::sqlite(directory.path());
    let senders = ThreadSenders {
        context: Some(crate::test_env::test_context()),
        ..Default::default()
    };
    let response = status("lost", &senders, &data);
    let receipt = response.launch.unwrap();
    assert_eq!(receipt.outcome, LaunchOutcome::Unknown);
    assert_eq!(receipt.reason, Some(LaunchReason::HistoryUnavailable));
    assert!(senders.launches.gates.lock().unwrap().is_empty());
}

#[test]
fn launch_transaction_restart_and_conflict_never_replay_preparation() {
    let directory = tempfile::tempdir().unwrap();
    let data = DataAccess::sqlite(directory.path());
    let senders = ThreadSenders {
        context: Some(crate::test_env::test_context()),
        ..Default::default()
    };
    let request = LaunchRequest {
        placement: Default::default(),
        spec: Default::default(),
        cwd: None,
        project: None,
        remote_host: None,
        new_project: None,
        metadata: Default::default(),
    };
    let journal = Journal::new(&data, &senders, "old.intent").unwrap();
    journal.ensure().unwrap();
    let mut original = fresh("old.intent", request.digest().unwrap());
    original.server_instance = "retired".into();
    original.phase = LaunchPhase::Starts;
    let mut revision = REV_ABSENT;
    journal.write(&original, &mut revision).unwrap();
    let observed = launch(
        "old.intent".into(),
        request.clone(),
        crate::ClientId::new(1),
        &senders,
        &data,
    )
    .launch
    .unwrap();
    assert_eq!(observed.outcome, LaunchOutcome::Unknown);
    assert_eq!(
        status("old.intent", &senders, &data).launch.unwrap(),
        observed
    );
    let mut web_request = request.clone();
    web_request.placement = AgentPlacement::NewTab(None);
    let conflicting_web = launch_with_preflight(
        "old.intent".into(),
        web_request,
        crate::ClientId::new(1),
        &senders,
        &data,
        OpeningPromptPolicy::Reject,
        None,
        None,
        LaunchSource::Web,
        |_| panic!("legacy recovery must not run preflight"),
    );
    assert_eq!(
        conflicting_web.launch.unwrap().outcome,
        LaunchOutcome::Conflict
    );
    let mut tagged = request.clone();
    tagged.metadata.insert(
        "yinz.lifecycle.worker".into(),
        serde_json::json!({"taskId": "t"}),
    );
    let tagged_conflict = launch(
        "old.intent".into(),
        tagged,
        crate::ClientId::new(1),
        &senders,
        &data,
    )
    .launch
    .unwrap();
    assert_eq!(tagged_conflict.outcome, LaunchOutcome::Conflict);
    // A malformed retry of a recorded ID is answered from that ID's history, not as a fresh
    // rejection that would claim no process started.
    let mut malformed = request.clone();
    malformed
        .metadata
        .insert(String::new(), serde_json::json!(1));
    let malformed_conflict = launch(
        "old.intent".into(),
        malformed,
        crate::ClientId::new(1),
        &senders,
        &data,
    )
    .launch
    .unwrap();
    assert_eq!(malformed_conflict.outcome, LaunchOutcome::Conflict);
    let mut different = request;
    different.cwd = Some("/different".into());
    let conflict = launch(
        "old.intent".into(),
        different,
        crate::ClientId::new(1),
        &senders,
        &data,
    )
    .launch
    .unwrap();
    assert_eq!(conflict.outcome, LaunchOutcome::Conflict);
    assert_eq!(journal.read().unwrap().unwrap().0, original);
    assert!(senders.launches.gates.lock().unwrap().is_empty());
}

/// Host coordinator fixture: Screen and PTY decisions are explicit, independently acknowledged
/// messages. Process non-execution itself is covered by the real-binary marker tests.
pub(crate) struct Host {
    pub(crate) senders: ThreadSenders,
    pub(crate) commands: yinz_test_support::Watched<Vec<yinz_types::input::command::RunCommand>>,
    resolutions: yinz_test_support::Watched<
        Vec<(
            yinz_types::agent::control::AgentPlacement,
            Option<yinz_types::pane_id::PaneId>,
        )>,
    >,
    threads: Vec<std::thread::JoinHandle<()>>,
}
#[derive(Clone, Copy, PartialEq)]
enum LostLaunchReply {
    None,
    Destination,
    Registration,
    Commit,
    Cleanup,
}
impl Host {
    pub(crate) fn new(reject: bool, register: bool, cancel: bool) -> Self {
        Self::with_lost_reply(reject, register, cancel, LostLaunchReply::None)
    }
    pub(crate) fn with_reservation(inspect: impl FnOnce() + Send + 'static) -> Self {
        Self::setup(
            false,
            true,
            false,
            LostLaunchReply::None,
            Some(Box::new(inspect)),
        )
    }
    fn with_lost_reply(reject: bool, register: bool, cancel: bool, lost: LostLaunchReply) -> Self {
        Self::setup(reject, register, cancel, lost, None)
    }
    fn setup(
        reject: bool,
        register: bool,
        cancel: bool,
        lost: LostLaunchReply,
        mut on_reservation: Option<Box<dyn FnOnce() + Send>>,
    ) -> Self {
        use yinz_bus::{pty::PtyInstruction, route::AgentTabPlacement};
        use yinz_runtime::channels::{self, SenderWithContext};
        use yinz_types::{
            internal_ids::{TabId, TerminalId},
            pane_id::PaneId,
        };
        let (screen_tx, screen) = channels::unbounded();
        let (pty_tx, pty) = channels::unbounded();
        let senders = ThreadSenders {
            context: Some(crate::test_env::test_context()),
            to_screen: Some(SenderWithContext::new(screen_tx)),
            to_pty: Some(SenderWithContext::new(pty_tx)),
            ..Default::default()
        };
        let runtime = senders.launches.clone();
        let resolutions = yinz_test_support::Watched::new(Vec::new());
        let observed_resolutions = resolutions.clone();
        let screen_thread = std::thread::spawn(move || {
            let lifetime = Arc::new(());
            loop {
                let (instruction, _) = screen.recv().unwrap();
                match instruction {
                    ScreenInstruction::Exit => break,
                    ScreenInstruction::ResolveAgentTab {
                        reply,
                        placement,
                        originating_pane,
                        launch,
                        ..
                    } => {
                        observed_resolutions
                            .lock()
                            .push((placement.clone(), originating_pane));
                        let destination = AgentTabPlacement {
                            tab_id: TabId::new(7),
                            lifetime: Arc::downgrade(&lifetime),
                            created: matches!(
                                placement,
                                yinz_types::agent::control::AgentPlacement::NewTab(_)
                                    | yinz_types::agent::control::AgentPlacement::NewTabInGroup(_)
                            ),
                            controller_ref: None,
                            stack_controller: None,
                        };
                        launch.destination(destination.clone());
                        if lost != LostLaunchReply::Destination {
                            let _ = reply.send(Ok(destination));
                        }
                    },
                    ScreenInstruction::RegisterAgentLaunch { spawned, reply } => {
                        if register && let PaneId::Terminal(terminal) = spawned.pane_id {
                            runtime.gate(terminal).unwrap().registered();
                        }
                        if lost != LostLaunchReply::Registration {
                            let _ = reply.send(register);
                        }
                    },
                    ScreenInstruction::CommitAgentLaunch { terminal_id, reply } => {
                        let accepted = runtime.gate(terminal_id).unwrap().handoff();
                        if lost != LostLaunchReply::Commit {
                            let _ = reply.send(accepted);
                        }
                    },
                    ScreenInstruction::ReleaseAgentLaunch { terminal_id, reply } => {
                        if let Some(gate) = runtime.gate(terminal_id) {
                            gate.layout_released();
                        }
                        let _ = reply.send(true);
                    },
                    ScreenInstruction::CleanupAgentTab(_, reply) => {
                        let _ = reply.send(true);
                    },
                    ScreenInstruction::ClosePane(..) => {},
                    ScreenInstruction::AgentControlReply(_, reply) => {
                        let _ = reply.send(AgentResponse::default());
                    },
                    other => panic!("unexpected Screen instruction: {other:?}"),
                }
            }
        });
        let runtime = senders.launches.clone();
        let commands = yinz_test_support::Watched::new(Vec::new());
        let observed = commands.clone();
        let pty_thread = std::thread::spawn(move || {
            let mut next = 0;
            loop {
                let (instruction, _) = pty.recv().unwrap();
                match instruction {
                    PtyInstruction::Exit => break,
                    PtyInstruction::SpawnTerminal(
                        Some(yinz_types::input::command::TerminalAction::RunCommand(command)),
                        _,
                        _,
                        _,
                        _,
                        Some(mut completion),
                        _,
                    ) => {
                        assert!(command.hold_on_start);
                        assert!(command.cwd.is_none());
                        let terminal = TerminalId::new(next);
                        next += 1;
                        let gate = completion.launch.as_ref().unwrap().clone();
                        gate.allocated(terminal);
                        runtime.gates.lock().unwrap().insert(terminal, gate.clone());
                        if reject {
                            gate.revoke(LaunchReason::PaneLimit);
                            completion.set_error_message("admission rejected".into());
                        } else {
                            gate.admit(LaunchSlot {
                                pane_id: PaneId::Terminal(terminal),
                                process_generation: terminal.get() as u64,
                                tab_id: TabId::new(7),
                                tab_incarnation: "tab".into(),
                                controller: None,
                                worker_region: None,
                                placement_generation: terminal.get() as u64,
                            });
                            if let Some(on_reservation) = on_reservation.take() {
                                on_reservation();
                            }
                            completion.set_affected_pane_id(PaneId::Terminal(terminal));
                            completion.complete_pane_placement(TabId::new(7));
                        }
                    },
                    PtyInstruction::StartAgentReservation {
                        terminal_id,
                        command,
                        mut completion,
                    } => {
                        let gate = runtime.gate(terminal_id).unwrap();
                        if cancel {
                            gate.revoke(LaunchReason::ControllerMoved);
                            completion.set_error_message("controller moved".into());
                        } else {
                            assert!(gate.claim());
                            gate.running();
                            observed.lock().push(command);
                        }
                    },
                    PtyInstruction::ClosePane(PaneId::Terminal(terminal), _) => {
                        if let Some(gate) = runtime.gate(terminal) {
                            if lost == LostLaunchReply::Cleanup {
                                gate.cleanup_unknown();
                            } else {
                                gate.cleaned();
                            }
                        }
                    },
                    other => panic!("unexpected PTY instruction: {other:?}"),
                }
            }
        });
        Self {
            senders,
            commands,
            resolutions,
            threads: vec![screen_thread, pty_thread],
        }
    }
}

#[test]
fn launch_transaction_carries_the_originating_pane_to_suppressed_destination_resolution() {
    use yinz_types::{
        agent::control::AgentPlacement,
        data::OriginatingPlugin,
        internal_ids::{PluginId, TabId},
        pane_id::PaneId,
    };

    let client = crate::ClientId::new(1);
    let origin = OriginatingPlugin::new(PluginId::new(42), client, Default::default());
    for (placement, origin) in [
        (AgentPlacement::Suppressed(None), Some(origin.clone())),
        (AgentPlacement::Suppressed(None), None),
        (
            AgentPlacement::Suppressed(Some(TabId::new(7))),
            Some(origin),
        ),
    ] {
        let (_root, data, mut request) = repository();
        request.placement = placement.clone();
        let host = Host::new(false, true, false);
        let receipt = launch_with_prepare(
            format!("{}.origin", server_instance()),
            request,
            client,
            &host.senders,
            &data,
            OpeningPromptPolicy::Reject,
            origin.clone(),
            None,
            None,
        )
        .launch
        .unwrap();
        assert_eq!(receipt.outcome, LaunchOutcome::Started, "{receipt:?}");
        assert_eq!(
            *host.resolutions.lock(),
            vec![(
                placement,
                origin
                    .as_ref()
                    .map(|origin| PaneId::Plugin(origin.plugin_id))
            )]
        );
        assert_eq!(host.commands.lock()[0].originating_plugin, origin);
    }
}

#[test]
fn launch_transaction_departure_retires_availability_without_claiming_process_exit() {
    let (_root, data, request) = repository();
    let host = Host::new(false, true, false);
    let id = format!("{}.departed", server_instance());
    let first = launch(
        id.clone(),
        request.clone(),
        crate::ClientId::new(1),
        &host.senders,
        &data,
    );
    assert_eq!(first.outcome, AgentOutcome::Ok);
    let original = first.launch.unwrap();
    let yinz_types::pane_id::PaneId::Terminal(terminal) =
        original.spawned.as_ref().unwrap().pane_id
    else {
        panic!("terminal worker");
    };
    let gate = host.senders.launches.gate(terminal).unwrap();
    gate.departed();
    for observed in [
        status(&id, &host.senders, &data),
        launch(id, request, crate::ClientId::new(2), &host.senders, &data),
    ] {
        assert_eq!(observed.outcome, AgentOutcome::StatusUnavailable);
        let receipt = observed.launch.unwrap();
        assert_eq!(receipt.outcome, LaunchOutcome::Started);
        assert_eq!(receipt.disposition, WorkerDisposition::Unknown);
        assert_eq!(receipt.process, ProcessState::Unknown);
        assert_eq!(receipt.spawned, original.spawned);
        assert_eq!(receipt.resources.slot, original.resources.slot);
        assert!(!receipt.resources.placeholder_owned);
        assert!(!receipt.resources.process_owned);
        assert!(!receipt.resources.cleanup_pending);
    }
    let state = gate.snapshot();
    assert!(!state.exited && !state.cleanup_started && !state.cleanup_confirmed);
    assert_eq!(host.commands.lock().len(), 1);
}

#[test]
fn launch_transaction_rerunning_a_pane_cannot_reuse_the_original_worker_receipt() {
    let (_root, data, request) = repository();
    let host = Host::new(false, true, false);
    let id = format!("{}.superseded", server_instance());
    let first = launch(
        id.clone(),
        request.clone(),
        crate::ClientId::new(1),
        &host.senders,
        &data,
    )
    .launch
    .unwrap();
    let yinz_types::pane_id::PaneId::Terminal(terminal) = first.spawned.unwrap().pane_id else {
        panic!("terminal worker");
    };
    let gate = host.senders.launches.gate(terminal).unwrap();
    gate.supersede();
    let observed = launch(
        id.clone(),
        request,
        crate::ClientId::new(2),
        &host.senders,
        &data,
    );
    assert_eq!(observed.outcome, AgentOutcome::StatusUnavailable);
    let receipt = observed.launch.unwrap();
    assert_eq!(receipt.outcome, LaunchOutcome::Started);
    assert_eq!(receipt.disposition, WorkerDisposition::Unknown);
    assert_eq!(
        receipt.process,
        ProcessState::Running,
        "replacement intent is not an exit acknowledgement"
    );
    gate.exited();
    assert_eq!(
        status(&id, &host.senders, &data)
            .launch
            .unwrap()
            .disposition,
        WorkerDisposition::Closed
    );
    assert_eq!(host.commands.lock().len(), 1);
}

#[test]
fn launch_transaction_lost_registration_and_commit_replies_observe_acknowledged_shared_state() {
    for lost in [LostLaunchReply::Registration, LostLaunchReply::Commit] {
        let (_root, data, request) = repository();
        let host = Host::with_lost_reply(false, true, false, lost);
        let id = format!("{}.lost-reply-{}", server_instance(), uuid::Uuid::new_v4());
        let first = launch(
            id.clone(),
            request.clone(),
            crate::ClientId::new(1),
            &host.senders,
            &data,
        )
        .launch
        .unwrap();
        assert_eq!(first.outcome, LaunchOutcome::Started);
        for _ in 0..2 {
            let observed = launch(
                id.clone(),
                request.clone(),
                crate::ClientId::new(2),
                &host.senders,
                &data,
            )
            .launch
            .unwrap();
            assert_eq!(observed.spawned, first.spawned);
            assert_eq!(observed.outcome, LaunchOutcome::Started);
        }
        assert_eq!(host.commands.lock().len(), 1);
    }
}

#[test]
fn launch_transaction_lost_destination_reply_is_unknown_and_cannot_replay_preparation() {
    let (root, data, mut request) = repository();
    request.placement = yinz_types::agent::control::AgentPlacement::NewTab(None);
    let host = Host::with_lost_reply(false, true, false, LostLaunchReply::Destination);
    let id = format!("{}.lost-destination", server_instance());
    for _ in 0..2 {
        let receipt = launch(
            id.clone(),
            request.clone(),
            crate::ClientId::new(1),
            &host.senders,
            &data,
        )
        .launch
        .unwrap();
        assert_eq!(receipt.outcome, LaunchOutcome::Unknown);
        assert_eq!(receipt.process, ProcessState::NotStarted);
        assert!(receipt.resources.cleanup_pending);
        assert!(receipt.resources.created_tab);
        assert_eq!(
            receipt.resources.checkout.unwrap().tab_id,
            Some(yinz_types::internal_ids::TabId::new(7))
        );
    }
    assert!(!root.path().join(".worktrees").exists());
    assert!(host.commands.lock().is_empty());
}

#[test]
fn launch_transaction_cleanup_failure_never_claims_confirmed_exit_or_replays_exec() {
    let (_root, data, request) = repository();
    let host = Host::with_lost_reply(false, false, false, LostLaunchReply::Cleanup);
    let id = format!("{}.lost-cleanup", server_instance());
    for _ in 0..2 {
        let receipt = launch(
            id.clone(),
            request.clone(),
            crate::ClientId::new(1),
            &host.senders,
            &data,
        )
        .launch
        .unwrap();
        assert_eq!(receipt.outcome, LaunchOutcome::Unknown);
        assert_eq!(receipt.process, ProcessState::Unknown);
        assert!(receipt.resources.cleanup_pending);
    }
    assert_eq!(host.commands.lock().len(), 1);
}
impl Drop for Host {
    fn drop(&mut self) {
        self.senders
            .send_to_screen(ScreenInstruction::Exit)
            .unwrap();
        self.senders
            .send_to_pty(yinz_bus::pty::PtyInstruction::Exit)
            .unwrap();
        for thread in self.threads.drain(..) {
            thread.join().unwrap();
        }
    }
}
pub(crate) fn repository() -> (tempfile::TempDir, DataAccess, LaunchRequest) {
    let root = tempfile::tempdir().unwrap();
    for args in [
        vec!["init", "-b", "main"],
        vec![
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "commit",
            "--allow-empty",
            "-m",
            "base",
        ],
    ] {
        assert!(std::process::Command::new("git")
            .arg("-C")
            .arg(root.path())
            .args(args)
            .output()
            .unwrap()
            .status
            .success());
    }
    let data = DataAccess::sqlite(&root.path().join("data"));
    let request = LaunchRequest {
        placement: yinz_types::agent::control::AgentPlacement::Tab(
            yinz_types::internal_ids::TabId::new(7),
        ),
        spec: yinz_types::agent::AgentSpawnSpec {
            kind: Some("codex".into()),
            branch: Some("review".into()),
            ..Default::default()
        },
        cwd: Some(root.path().to_owned()),
        project: None,
        remote_host: None,
        new_project: None,
        metadata: Default::default(),
    };
    (root, data, request)
}
#[test]
fn launch_transaction_admission_rejection_precedes_all_git_preparation() {
    let (root, data, request) = repository();
    let host = Host::new(true, true, false);
    let receipt = launch(
        format!("{}.capacity", server_instance()),
        request,
        crate::ClientId::new(1),
        &host.senders,
        &data,
    )
    .launch
    .unwrap();
    assert_eq!(receipt.outcome, LaunchOutcome::Rejected);
    assert_eq!(receipt.reason, Some(LaunchReason::PaneLimit));
    assert_eq!(receipt.process, ProcessState::NotStarted);
    assert!(!receipt.resources.cleanup_pending);
    assert!(!root.path().join(".worktrees").exists());
    assert!(host.commands.lock().is_empty());
}
#[test]
fn launch_transaction_registration_failure_retains_created_git_resources_with_provenance() {
    let (root, data, request) = repository();
    let host = Host::new(false, false, false);
    let receipt = launch(
        format!("{}.registration", server_instance()),
        request,
        crate::ClientId::new(1),
        &host.senders,
        &data,
    )
    .launch
    .unwrap();
    assert_eq!(receipt.outcome, LaunchOutcome::Failed);
    assert!(!receipt.resources.cleanup_pending);
    assert!(root.path().join(".worktrees/review/.git").exists());
    assert!(receipt
        .resources
        .git
        .iter()
        .any(|resource| resource.kind == GitResourceKind::Worktree
            && resource.ownership == ResourceOwnership::Created));
    assert_eq!(host.commands.lock().len(), 1);
}
#[test]
fn launch_transaction_matching_retries_and_conflicting_requests_do_not_repeat_checkout_or_exec() {
    let (root, data, request) = repository();
    let host = Host::new(false, true, false);
    let id = format!("{}.once", server_instance());
    let first = launch(
        id.clone(),
        request.clone(),
        crate::ClientId::new(1),
        &host.senders,
        &data,
    );
    assert_eq!(
        first.launch.as_ref().unwrap().outcome,
        LaunchOutcome::Started,
        "{first:?}"
    );
    let second = launch(
        id.clone(),
        request.clone(),
        crate::ClientId::new(2),
        &host.senders,
        &data,
    );
    assert_eq!(second.spawned, first.spawned);
    let mut different = request;
    different.spec.model = Some("different".into());
    assert_eq!(
        launch(id, different, crate::ClientId::new(1), &host.senders, &data)
            .launch
            .unwrap()
            .outcome,
        LaunchOutcome::Conflict
    );
    assert_eq!(host.commands.lock().len(), 1);
    assert!(!root.path().join(".worktrees/review-2").exists());
}

#[test]
fn launch_transaction_history_loss_in_a_live_server_does_not_repeat_exec() {
    let (_root, data, request) = repository();
    let host = Host::new(false, true, false);
    let id = format!("{}.history", server_instance());
    let first = launch(
        id.clone(),
        request.clone(),
        crate::ClientId::new(1),
        &host.senders,
        &data,
    );
    assert_eq!(first.launch.unwrap().outcome, LaunchOutcome::Started);
    data.plugin_data()
        .apply(
            NS,
            &[Mutation::delete(
                ENTITY,
                Pred::eq("uid", Journal::new(&data, &host.senders, &id).unwrap().uid),
            )],
        )
        .unwrap();
    assert_eq!(
        launch(id, request, crate::ClientId::new(1), &host.senders, &data)
            .launch
            .unwrap()
            .outcome,
        LaunchOutcome::Started
    );
    assert_eq!(host.commands.lock().len(), 1);
}

#[test]
fn launch_transaction_partial_project_failure_retains_directory_with_project_provenance() {
    let (root, data, mut request) = repository();
    let target = root.path().join("new-project");
    request.spec.branch = None;
    request.new_project = Some(("project".into(), target.clone()));
    let host = Host::new(false, true, false);
    let receipt = launch_with_prepare(
        format!("{}.partial-project", server_instance()),
        request,
        crate::ClientId::new(1),
        &host.senders,
        &data,
        OpeningPromptPolicy::Reject,
        None,
        None,
        Some(Box::new(|_| {
            std::fs::create_dir(&target).unwrap();
            std::fs::write(target.join("retained-user-content"), "preserve").unwrap();
            Err(AgentSpawnError::failed(
                "project materialization interrupted",
                Some(yinz_types::agent::AgentLaunchResources {
                    cwd: Some(target.clone()),
                    ..Default::default()
                }),
            ))
        })),
    )
    .launch
    .unwrap();
    assert_eq!(receipt.outcome, LaunchOutcome::Failed);
    assert_eq!(receipt.process, ProcessState::NotStarted);
    assert!(!receipt.resources.cleanup_pending);
    assert_eq!(
        receipt.resources.git[0].kind,
        GitResourceKind::ProjectDirectory
    );
    assert_eq!(
        receipt.resources.git[0].ownership,
        ResourceOwnership::RetainedAttempt
    );
    assert_eq!(receipt.resources.git[0].path, target);
    assert_eq!(
        std::fs::read_to_string(target.join("retained-user-content")).unwrap(),
        "preserve"
    );
    assert!(host.commands.lock().is_empty());
}

#[test]
fn launch_transaction_preparation_failure_retains_attempted_checkout_without_process_uncertainty() {
    let (root, data, request) = repository();
    std::fs::write(root.path().join(".worktrees"), "occupied").unwrap();
    let host = Host::new(false, true, false);
    let receipt = launch(
        format!("{}.prepare", server_instance()),
        request,
        crate::ClientId::new(1),
        &host.senders,
        &data,
    )
    .launch
    .unwrap();
    assert_eq!(receipt.outcome, LaunchOutcome::Failed);
    assert_eq!(receipt.process, ProcessState::NotStarted);
    assert!(!receipt.resources.cleanup_pending);
    assert_eq!(
        receipt.resources.git[0].ownership,
        ResourceOwnership::RetainedAttempt
    );
    assert_eq!(
        receipt.resources.git[0].path,
        root.path().join(".worktrees/review")
    );
    assert!(host.commands.lock().is_empty());
}

#[test]
fn launch_transaction_revoked_preparation_is_cancelled_without_provider_execution() {
    let (_root, data, request) = repository();
    let host = Host::new(false, true, true);
    let receipt = launch(
        format!("{}.moved", server_instance()),
        request,
        crate::ClientId::new(1),
        &host.senders,
        &data,
    )
    .launch
    .unwrap();
    assert_eq!(receipt.outcome, LaunchOutcome::Cancelled);
    assert_eq!(receipt.reason, Some(LaunchReason::ControllerMoved));
    assert_eq!(receipt.process, ProcessState::NotStarted);
    assert!(!receipt.resources.cleanup_pending);
    assert!(host.commands.lock().is_empty());
}

#[test]
fn launch_transaction_revoked_launch_stays_pending_until_preparation_resources_are_recorded() {
    use std::{sync::mpsc, time::Duration};
    use yinz_bus::pty::PtyInstruction;
    use yinz_types::pane_id::PaneId;

    for preparation_fails in [false, true] {
        let (root, data, request) = repository();
        if preparation_fails {
            std::fs::write(root.path().join(".worktrees"), "occupied").unwrap();
        }
        let host = Host::new(false, true, true);
        let id = format!("{}.blocked", server_instance());
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let worker = {
            let data = data.clone();
            let senders = host.senders.clone();
            let request = request.clone();
            let id = id.clone();
            std::thread::spawn(move || {
                let cwd = request.cwd.clone();
                launch_with_prepare(
                    id,
                    request,
                    crate::ClientId::new(1),
                    &senders,
                    &data,
                    OpeningPromptPolicy::Reject,
                    None,
                    None,
                    Some(Box::new(|spec| {
                        entered_tx.send(()).unwrap();
                        release_rx.recv_timeout(Duration::from_secs(30)).unwrap();
                        prepare_automation_agent(
                            &crate::test_env::test_paths(),
                            spec,
                            cwd,
                            None,
                            None,
                            &data,
                            &senders.session.current(),
                        )
                    })),
                )
            })
        };
        entered_rx.recv_timeout(Duration::from_secs(30)).unwrap();
        let gate = host
            .senders
            .launches
            .gates
            .lock()
            .unwrap()
            .values()
            .next()
            .unwrap()
            .clone();
        let terminal_id = gate.snapshot().allocated.unwrap();
        gate.revoke(LaunchReason::ControllerMoved);
        let (reply, receiver) = mpsc::channel();
        host.senders
            .send_to_screen(ScreenInstruction::ReleaseAgentLaunch { terminal_id, reply })
            .unwrap();
        assert!(receiver.recv_timeout(Duration::from_secs(30)).unwrap());
        host.senders
            .send_to_pty(PtyInstruction::ClosePane(
                PaneId::Terminal(terminal_id),
                None,
            ))
            .unwrap();
        assert!(gate.wait_cleanup(Duration::from_secs(30)));
        let observed = status(&id, &host.senders, &data).launch.unwrap();
        let retry = launch(
            id.clone(),
            request,
            crate::ClientId::new(2),
            &host.senders,
            &data,
        )
        .launch
        .unwrap();
        release_tx.send(()).unwrap();
        let finished = worker.join().unwrap().launch.unwrap();

        for pending in [observed, retry] {
            assert_eq!(pending.outcome, LaunchOutcome::Pending);
            assert_eq!(pending.phase, LaunchPhase::Aborts);
            assert!(pending.resources.cleanup_pending);
            assert_eq!(pending.reason, Some(LaunchReason::ControllerMoved));
        }
        assert_eq!(finished.outcome, LaunchOutcome::Cancelled);
        assert_eq!(finished.phase, LaunchPhase::Finished);
        assert!(!finished.resources.cleanup_pending);
        assert_eq!(finished.process, ProcessState::NotStarted);
        let checkout = root.path().join(".worktrees/review");
        assert_eq!(
            finished.resources.checkout.as_ref().unwrap().cwd.as_ref(),
            Some(&checkout)
        );
        assert_eq!(finished.resources.git[0].path, checkout);
        assert!(host.commands.lock().is_empty());
        assert_eq!(
            Journal::new(&data, &host.senders, &id)
                .unwrap()
                .read()
                .unwrap()
                .unwrap()
                .0,
            finished
        );
    }
}

#[test]
fn launch_transaction_concurrent_identical_requests_observe_the_original_preparation() {
    let (root, data, request) = repository();
    let host = Host::new(false, true, false);
    let id = format!("{}.concurrent", server_instance());
    let entered = Arc::new(std::sync::Barrier::new(2));
    let release = Arc::new(std::sync::Barrier::new(2));
    let worker = {
        let entered = entered.clone();
        let release = release.clone();
        let data = data.clone();
        let senders = host.senders.clone();
        let request = request.clone();
        let id = id.clone();
        std::thread::spawn(move || {
            let cwd = request.cwd.clone();
            launch_with_prepare(
                id,
                request,
                crate::ClientId::new(1),
                &senders,
                &data,
                OpeningPromptPolicy::Reject,
                None,
                None,
                Some(Box::new(|spec| {
                    entered.wait();
                    release.wait();
                    prepare_automation_agent(
                        &crate::test_env::test_paths(),
                        spec,
                        cwd,
                        None,
                        None,
                        &data,
                        &senders.session.current(),
                    )
                })),
            )
        })
    };
    entered.wait();
    let observed = launch(id, request, crate::ClientId::new(2), &host.senders, &data);
    assert_eq!(observed.launch.unwrap().outcome, LaunchOutcome::Pending);
    assert!(!root.path().join(".worktrees").exists());
    release.wait();
    assert_eq!(
        worker.join().unwrap().launch.unwrap().outcome,
        LaunchOutcome::Started
    );
    assert_eq!(host.commands.lock().len(), 1);
}

#[test]
fn launch_transaction_automation_rejects_opening_prompts_before_allocating_resources() {
    for (prompt, reuse_prompt) in [
        (Some(""), None),
        (Some("opening task"), None),
        (None, Some("reused task")),
    ] {
        let (root, data, mut request) = repository();
        let host = Host::new(false, true, false);
        request.spec.prompt = prompt.map(str::to_owned);
        request.spec.reuse_prompt = reuse_prompt.map(str::to_owned);
        let response = launch(
            format!("{}.prompt", server_instance()),
            request,
            crate::ClientId::new(1),
            &host.senders,
            &data,
        );
        assert_eq!(response.outcome, AgentOutcome::Rejected);
        assert!(response
            .message
            .unwrap()
            .contains("does not accept prompt or reuse_prompt"));
        let receipt = response.launch.unwrap();
        assert_eq!(receipt.process, ProcessState::NotStarted);
        assert!(!receipt.resources.terminal_allocated);
        assert!(!root.path().join(".worktrees").exists());
        assert!(host.senders.launches.gates.lock().unwrap().is_empty());
        assert!(host.commands.lock().is_empty());
    }
}

#[test]
fn launch_transaction_plugin_spawn_preserves_origin_and_legacy_response() {
    let (root, data, request) = repository();
    let host = Host::new(false, true, false);
    let mut env = crate::test_env::test_env();
    env.senders = host.senders.clone();
    env.data_access = Arc::new(data);
    env.plugin_cwd = root.path().to_owned();
    // Use the permission-gated public dispatch, with precisely the existing SpawnAgent right.
    *env.permissions.lock().unwrap() = Some(std::collections::HashSet::from([
        yinz_types::data::PermissionType::RunCommands,
    ]));
    for (terminal, (prompt, reuse_prompt, reuse, expected_prompt)) in [
        ("", None, false, None),
        (
            "opening task",
            Some("reused task"),
            false,
            Some("opening task"),
        ),
        (
            "opening task",
            Some("reused task"),
            true,
            Some("reused task"),
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let mut spec = request.spec.clone();
        spec.prompt = Some(prompt.into());
        spec.reuse_prompt = reuse_prompt.map(str::to_owned);
        spec.reuse = Some(reuse);
        let reply = super::super::run_plugin_command(
            &mut env,
            yinz_types::data::PluginCommand::SpawnAgent {
                spec,
                source_directory: None,
                cwd: None,
                name: Some("worker".into()),
                context: std::collections::BTreeMap::from([(
                    "original-context".into(),
                    "preserved".into(),
                )]),
                start_suppressed: false,
            },
        )
        .unwrap();
        let branch = if terminal == 1 { "review-2" } else { "review" };
        let cwd = root
            .path()
            .join(".worktrees")
            .join(branch)
            .canonicalize()
            .unwrap();
        assert!(cwd.join(".git").exists());
        assert_eq!(
            reply.expect_json(),
            serde_json::json!({"pane_id":{"Terminal":terminal}, "branch":branch, "cwd":cwd.display().to_string()})
        );
        let commands = host.commands.lock();
        let command = commands.last().unwrap();
        assert!(!command.args.iter().any(String::is_empty));
        for prompt in ["opening task", "reused task"] {
            assert_eq!(
                command.args.iter().any(|arg| arg == prompt),
                expected_prompt == Some(prompt),
                "{command:?}"
            );
        }
        let origin = command.originating_plugin.as_ref().unwrap();
        assert_eq!(origin.plugin_id, env.plugin_id);
        assert_eq!(origin.context["original-context"], "preserved");
        assert_eq!(
            origin.context[yinz_types::data::AGENT_PANE_CONTEXT],
            "codex"
        );
    }
}

#[test]
fn spawn_agent_current_directory_serializes_null_branch_and_resolved_cwd() {
    const CHILD_ROOT: &str = "YINZ_TEST_SPAWN_AGENT_DETACHED_ROOT";
    const TEST: &str = "yinz_exports::launch_transaction::tests::spawn_agent_current_directory_serializes_null_branch_and_resolved_cwd";
    if let Some(root) = std::env::var_os(CHILD_ROOT) {
        assert_detached_spawn_reply(Path::new(&root));
        return;
    }

    // The exact child test and all Git processes it starts share private settings.
    let root = tempfile::tempdir().expect("create SpawnAgent fixture root");
    let root_path = root.path().canonicalize().expect("resolve fixture root");
    let trace = root_path.join("dispatch-trace.jsonl");
    let mut child = Command::new(std::env::current_exe().expect("find test binary"));
    for (name, _) in std::env::vars_os() {
        if name.as_encoded_bytes().starts_with(b"GIT_") {
            child.env_remove(name);
        }
    }
    let output = child
        .args(["--exact", TEST, "--nocapture"])
        .env(CHILD_ROOT, &root_path)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TRACE2_EVENT", &trace)
        .output()
        .expect("run exact SpawnAgent child test");
    assert!(
        output.status.success() && trace.is_file(),
        "SpawnAgent child exited with {}, trace exists: {}\nstdout:\n{}\nstderr:\n{}",
        output.status,
        trace.is_file(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
}

fn assert_detached_spawn_reply(root: &Path) {
    let checkout = root.join("checkout");
    std::fs::create_dir(&checkout).expect("create detached checkout directory");
    let git = |args: &[&str]| {
        Command::new("git")
            .current_dir(&checkout)
            .env_remove("GIT_TRACE2_EVENT")
            .args([
                "-c",
                "core.hooksPath=/dev/null",
                "-c",
                "core.fsmonitor=false",
            ])
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .output()
            .unwrap_or_else(|error| panic!("run git {args:?}: {error}"))
    };
    for args in [
        &["init", "-b", "main", "--template="][..],
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "commit",
            "--allow-empty",
            "-m",
            "base",
        ],
        &["checkout", "--detach", "HEAD"],
    ] {
        let output = git(args);
        assert!(
            output.status.success(),
            "git {args:?} exited with {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr),
        );
    }
    let branch = git(&["symbolic-ref", "--quiet", "HEAD"]);
    assert!(
        branch.status.code() == Some(1) && branch.stdout.is_empty(),
        "expected detached HEAD, got {}: {}{}",
        branch.status,
        String::from_utf8_lossy(&branch.stdout),
        String::from_utf8_lossy(&branch.stderr),
    );
    let checkout = checkout.canonicalize().expect("resolve detached checkout");

    let host = Host::new(false, true, false);
    let mut env = crate::test_env::test_env();
    env.senders = host.senders.clone();
    env.data_access = Arc::new(DataAccess::sqlite(root));
    env.plugin_cwd = checkout.clone();
    *env.permissions.lock().unwrap() = Some(std::collections::HashSet::from([
        yinz_types::data::PermissionType::RunCommands,
    ]));
    let reply = super::super::run_plugin_command(
        &mut env,
        yinz_types::data::PluginCommand::SpawnAgent {
            spec: yinz_types::agent::AgentSpawnSpec {
                command: Some("/usr/bin/true".into()),
                allow_outside_worktree: Some(true),
                ..Default::default()
            },
            source_directory: None,
            cwd: None,
            name: None,
            context: Default::default(),
            start_suppressed: false,
        },
    )
    .expect("dispatch granted SpawnAgent");

    // Capture dispatch's Git evidence before the independent parser call emits its own trace.
    let trace = std::fs::read_to_string(root.join("dispatch-trace.jsonl"))
        .expect("read dispatch Git trace");
    assert_checkout_lookup(&trace, &checkout);
    let worktree = super::super::agent_launch::worktree_at(&checkout, &checkout)
        .expect("query detached checkout")
        .expect("match detached checkout");
    assert_eq!(
        worktree
            .path
            .canonicalize()
            .expect("resolve matched checkout"),
        checkout,
    );
    assert_eq!(worktree.branch, None);
    assert_eq!(
        reply.expect_json(),
        serde_json::json!({
            "pane_id": {"Terminal": 0},
            "branch": null,
            "cwd": checkout.display().to_string(),
        }),
    );
}

fn assert_checkout_lookup(trace: &str, checkout: &Path) {
    #[derive(serde::Deserialize)]
    #[serde(tag = "event", rename_all = "snake_case")]
    enum Event {
        Start {
            sid: String,
            argv: Vec<String>,
        },
        Exit {
            sid: String,
            code: i32,
        },
        #[serde(other)]
        Other,
    }
    let events: Vec<Event> = trace
        .lines()
        .enumerate()
        .map(|(index, line)| {
            serde_json::from_str(line).unwrap_or_else(|error| {
                panic!("invalid Git trace line {}: {error}: {line}", index + 1)
            })
        })
        .collect();
    let checkout = checkout.to_str().expect("checkout path in Git trace");
    for args in [
        &["worktree", "list", "--porcelain", "-z"][..],
        &["rev-parse", "--path-format=absolute", "--git-dir"],
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        &["rev-parse", "--path-format=absolute", "--show-toplevel"],
    ] {
        let expected = ["git", "-C", checkout]
            .into_iter()
            .chain(args.iter().copied());
        let (start, sid) = events
            .iter()
            .enumerate()
            .find_map(|(index, event)| match event {
                Event::Start { sid, argv }
                    if argv.iter().map(String::as_str).eq(expected.clone()) =>
                {
                    Some((index, sid))
                },
                _ => None,
            })
            .unwrap_or_else(|| panic!("missing dispatch start for git -C {checkout:?} {args:?}"));
        let code = events[start + 1..].iter().find_map(|event| match event {
            Event::Exit { sid: exited, code } if exited == sid => Some(*code),
            _ => None,
        });
        assert_eq!(
            code,
            Some(0),
            "dispatch exit for git -C {checkout:?} {args:?}"
        );
    }
}

#[test]
fn retired_provider_modal_stale_choice() {
    modal_provider(false);
}
#[test]
fn retired_provider_modal_pinned_launch() {
    modal_provider(true);
}

fn modal_provider(available: bool) {
    use yinz_types::agent::provider::{register, unregister_owner, AgentProvider};
    let (root, data, mut request) = repository();
    let host = Host::with_reservation(|| {
        assert!(unregister_owner(805));
    });
    let mut env = crate::test_env::test_env();
    env.senders = host.senders.clone();
    env.data_access = Arc::new(data);
    env.plugin_cwd = root.path().to_owned();
    env.builtin_sdk = true;
    env.plugin_config.location = yinz_types::input::layout::RunPluginLocation::Yinz(
        yinz_types::data::PluginTag::new("new-agent"),
    );
    *env.permissions.lock().unwrap() = Some(std::collections::HashSet::from([
        yinz_types::data::PermissionType::RunCommands,
    ]));
    let mut provider = AgentProvider {
        kind: "samplebot".into(),
        executable: "/opt/bin/modal-worker".into(),
        ..Default::default()
    };
    provider.launch.args = vec!["--selected".into()];
    register(805, provider).unwrap();
    if !available {
        assert!(unregister_owner(805));
    }
    request.spec.kind = Some("Samplebot".into());
    request.spec.worktree = Some(true);
    let command = yinz_types::data::PluginCommand::SpawnAgent {
        spec: request.spec,
        source_directory: None,
        cwd: None,
        name: None,
        context: Default::default(),
        start_suppressed: false,
    };
    let result = super::super::run_plugin_command(&mut env, command);
    if available {
        result.unwrap();
        let commands = host.commands.lock();
        assert_eq!(commands.len(), 1);
        let command = &commands[0];
        assert_eq!(
            command.command,
            std::path::Path::new("/opt/bin/modal-worker")
        );
        assert!(command.args.contains(&"--selected".into()));
        assert!(command.originating_plugin.is_some());
    } else {
        assert!(format!("{:#}", result.err().unwrap()).contains("Provider is unavailable"));
        assert!(host.resolutions.lock().is_empty());
        assert!(host.commands.lock().is_empty());
        assert!(!root.path().join(".worktrees/review").exists());
    }
}

/// A repository whose `review` branch is checked out in a worktree that is gone, and a request to
/// join that worktree.
fn missing_worktree() -> (
    tempfile::TempDir,
    DataAccess,
    LaunchRequest,
    std::path::PathBuf,
) {
    let (root, data, mut request) = repository();
    let gone = root.path().canonicalize().unwrap().join("review-folder");
    let added = Command::new("git")
        .arg("-C")
        .arg(root.path())
        .args(["worktree", "add", "-q", "-b", "review"])
        .arg(&gone)
        .output()
        .unwrap();
    assert!(added.status.success(), "{added:?}");
    std::fs::remove_dir_all(&gone).unwrap();
    request.spec.reuse = Some(true);
    (root, data, request, gone)
}

impl Host {
    fn assert_untouched(&self) {
        assert!(self.resolutions.lock().is_empty(), "no tab was asked for");
        assert!(self.commands.lock().is_empty(), "no agent was started");
        // The fixture records a gate for every reserved pane.
        assert!(self.senders.launches.gates.lock().unwrap().is_empty());
    }
}

#[test]
fn launch_transaction_refuses_a_missing_worktree_before_it_reserves_a_pane() {
    for (placement, worktree) in [
        (AgentPlacement::NewTab(None), None),
        (AgentPlacement::NewTab(None), Some(false)),
        (AgentPlacement::Automatic, Some(true)),
    ] {
        let (_root, data, mut request, gone) = missing_worktree();
        request.placement = placement;
        request.spec.worktree = worktree;
        let host = Host::new(false, true, false);
        let id = format!("{}.missing-worktree", server_instance());
        let ask = || {
            launch(
                id.clone(),
                request.clone(),
                crate::ClientId::new(1),
                &host.senders,
                &data,
            )
        };
        let refused = ask();
        assert_eq!(refused.outcome, AgentOutcome::Rejected, "{refused:?}");
        let message = refused.message.unwrap();
        assert!(message.contains(gone.to_str().unwrap()), "{message}");
        assert!(message.contains("git worktree prune"), "{message}");
        let receipt = refused.launch.unwrap();
        assert_eq!(receipt.outcome, LaunchOutcome::Rejected);
        assert_eq!(receipt.process, ProcessState::NotStarted);
        // The same launch ID answers from its receipt, also when the folder is back.
        std::fs::create_dir(&gone).unwrap();
        std::fs::write(gone.join(".git"), "").unwrap();
        assert_eq!(ask().launch.unwrap(), receipt);
        host.assert_untouched();
    }
}

#[test]
fn launch_transaction_plugin_spawn_refuses_a_missing_worktree_before_it_reserves_a_pane() {
    let (root, data, request, gone) = missing_worktree();
    let host = Host::new(false, true, false);
    let mut env = crate::test_env::test_env();
    env.senders = host.senders.clone();
    env.data_access = Arc::new(data);
    env.plugin_cwd = root.path().to_owned();
    *env.permissions.lock().unwrap() = Some(std::collections::HashSet::from([
        yinz_types::data::PermissionType::RunCommands,
    ]));
    let spawn = yinz_types::data::PluginCommand::SpawnAgent {
        spec: request.spec,
        source_directory: None,
        cwd: None,
        name: None,
        context: Default::default(),
        start_suppressed: false,
    };
    let Err(error) = super::super::run_plugin_command(&mut env, spawn) else {
        panic!("the worktree is gone");
    };
    let error = format!("{error:#}");
    assert!(error.contains(gone.to_str().unwrap()), "{error}");
    host.assert_untouched();
}

/// The folder can also disappear after its preparation. Both pty backends call `prepare_command`,
/// which must refuse the start instead of choosing another folder.
#[test]
fn launch_transaction_agent_command_refuses_a_folder_that_disappeared() {
    let (_root, data, request) = repository();
    let host = Host::new(false, true, false);
    let launched = |name: &str, request: LaunchRequest| {
        let response = launch(
            format!("{}.{name}", server_instance()),
            request,
            crate::ClientId::new(1),
            &host.senders,
            &data,
        );
        let outcome = response.launch.as_ref().unwrap().outcome;
        assert_eq!(outcome, LaunchOutcome::Started, "{response:?}");
        host.commands.lock().last().unwrap().clone()
    };
    let command = launched("missing-folder", request.clone());
    let cwd = command.cwd.clone().unwrap();
    let prepared = yinz_process::command::prepare_command(&command).unwrap();
    assert_eq!(prepared.get_current_dir(), Some(cwd.as_path()));
    std::fs::remove_dir_all(&cwd).unwrap();
    let error = yinz_process::command::prepare_command(&command).unwrap_err();
    let error = format!("{error:#}");
    assert!(error.contains(cwd.to_str().unwrap()), "{error}");

    // The folder of an SSH agent is on the other machine.
    let mut remote = request;
    remote.spec.branch = None;
    remote.spec.allow_outside_worktree = Some(true);
    remote.cwd = Some("/srv/project".into());
    remote.remote_host = Some("build".into());
    assert!(!launched("remote", remote).require_cwd);
}
