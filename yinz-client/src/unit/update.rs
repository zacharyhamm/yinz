use super::*;

fn poll(updates: &mut Updates, token: &str) -> Result<ClientReply> {
    updates.handle(
        "poll",
        ClientRequest::Poll {
            token: token.into(),
        },
    )
}

fn finished(updates: &mut Updates, token: &str, request: ParticipantRequest) {
    let (sender, receiver) = mpsc::channel();
    sender
        .send(Ok(serde_json::json!({"phase": "published"})))
        .unwrap();
    updates.jobs.insert(
        (0, token.into()),
        Job {
            request,
            result: None,
            replay: Replay::Evictable,
            receiver,
        },
    );
}

#[test]
fn repeated_requests_return_original_result_and_conflicting_tokens_are_rejected() {
    let mut updates = Updates::new(None);
    let request = ParticipantRequest::Publish {
        operation: "operation-1".into(),
    };
    finished(&mut updates, "publish", request.clone());
    let first = updates
        .handle("publish", ClientRequest::Participant(request.clone()))
        .unwrap();
    assert_eq!(
        first,
        updates
            .handle("publish", ClientRequest::Participant(request))
            .unwrap()
    );
    assert_eq!(updates.published.as_deref(), Some("operation-1"));
    assert!(updates
        .handle(
            "publish",
            ClientRequest::Participant(ParticipantRequest::Rollback {
                operation: "operation-1".into(),
                prepare_unconfirmed: false,
            })
        )
        .is_err());
    assert_eq!(updates.jobs.len(), 1);
}

#[test]
fn polling_a_disconnected_worker_preserves_uncertain_ownership() {
    let mut updates = Updates::new(None);
    let (_sender, receiver) = mpsc::channel();
    drop(_sender);
    updates.jobs.insert(
        (0, "publish".into()),
        Job {
            request: ParticipantRequest::Publish {
                operation: "operation-1".into(),
            },
            result: None,
            replay: Replay::Evictable,
            receiver,
        },
    );
    assert!(poll(&mut updates, "publish")
        .unwrap_err()
        .to_string()
        .contains("journal"));
    assert!(updates.published.is_none());
    assert!(poll(&mut updates, "unknown").is_err());
}

#[test]
fn restart_requires_exact_published_operation_installation_and_existing_session_target() {
    let mut updates = Updates::new(None);
    let executable = std::fs::canonicalize("/usr/bin/true").unwrap();
    updates.executable = Ok(executable.clone());
    let mut target = SessionConnection {
        name: Some("same-session".into()),
        ..Default::default()
    };
    assert!(updates
        .validate_restart("operation-1", &executable, &target)
        .is_err());
    updates.published = Some("operation-1".into());
    assert!(updates
        .validate_restart("operation-2", &executable, &target)
        .is_err());
    assert!(updates
        .validate_restart("operation-1", Path::new("/other/executable"), &target)
        .is_err());
    assert!(updates
        .validate_restart("operation-1", &executable, &target)
        .is_ok());
    target.cwd = Some("/tmp".into());
    assert!(updates
        .validate_restart("operation-1", &executable, &target)
        .is_err());
    target.cwd = None;
    target.name = None;
    assert!(updates
        .validate_restart("operation-1", &executable, &target)
        .is_err());
}

#[test]
fn resume_preserves_remote_destination_configuration_and_focus() {
    let resume = Resume {
        operation: "operation-1".into(),
        source_client: yinz_types::data::ClientId::new(1),
        cli_args: yinz_cli::args::CliArgs {
            config: Some("/custom/config.kdl".into()),
            data_dir: Some("/custom/data".into()),
            ..Default::default()
        },
        config: yinz_config::config::Config::from_default_assets().unwrap(),
        layout_dir: None,
        options: Default::default(),
        remote_host: Some("user@host".into()),
        target: SessionConnection {
            name: Some("session".into()),
            tab_position: Some(yinz_types::internal_ids::TabNumber::new(2)),
            pane_id: Some(yinz_types::pane_id::PaneId::Terminal(
                yinz_types::internal_ids::TerminalId::new(42),
            )),
            ..Default::default()
        },
    };
    let restored = Resume::decode(
        &serde_json::to_vec(&resume).unwrap(),
        &yinz_runtime::ConfigSearch::empty(),
    )
    .unwrap();
    assert_eq!(restored.remote_host, resume.remote_host);
    assert_eq!(restored.cli_args.config, resume.cli_args.config);
    assert_eq!(restored.cli_args.data_dir, resume.cli_args.data_dir);
    assert_eq!(restored.target, resume.target);
    assert_eq!(restored.config.keybinds, resume.config.keybinds);
}

/// The resumed client parses its captured configuration against the session's layout dir, so
/// a layout its actions name by bare name still resolves.
#[test]
fn resume_resolves_named_user_layouts_in_the_session_layout_dir() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("layouts")).unwrap();
    std::fs::write(dir.path().join("layouts/dev.kdl"), "layout { pane; }\n").unwrap();
    let config = yinz_config::config::Config::from_kdl_in(
        r#"keybinds { normal { bind "Alt y" { NewTab { layout "dev"; }; }; }; }"#,
        None,
        Some(&dir.path().join("layouts")),
    )
    .unwrap();
    let resume = Resume {
        operation: "operation-1".into(),
        source_client: yinz_types::data::ClientId::new(1),
        cli_args: yinz_cli::args::CliArgs {
            config_dir: Some(dir.path().into()),
            ..Default::default()
        },
        config: config.clone(),
        layout_dir: Some(dir.path().join("layouts")),
        options: Default::default(),
        remote_host: None,
        target: SessionConnection {
            name: Some("session".into()),
            ..Default::default()
        },
    };
    let bytes = serde_json::to_vec(&resume).unwrap();
    let restored = Resume::decode(&bytes, &yinz_runtime::ConfigSearch::empty()).unwrap();
    assert_eq!(restored.config.keybinds, config.keybinds);

    // With no config dir to find the layout in, its binding stays without one.
    let mut without_dir = resume;
    without_dir.cli_args.config_dir = None;
    let bytes = serde_json::to_vec(&without_dir).unwrap();
    let restored = Resume::decode(&bytes, &yinz_runtime::ConfigSearch::empty()).unwrap();
    let [unresolved] = restored.config.unresolved_layouts().try_into().unwrap();
    assert_eq!(unresolved.layout, std::path::Path::new("dev"));
}

/// What the client had loaded, or not, is what the resumed client has, whatever became of the
/// files in between.
#[test]
fn resume_keeps_the_layouts_of_bindings_as_the_client_had_them() {
    let dir = tempfile::tempdir().unwrap();
    let layouts = dir.path().join("layouts");
    std::fs::create_dir(&layouts).unwrap();
    let compact = layouts.join("compact.kdl");
    std::fs::write(&compact, "layout {\n").unwrap();
    std::fs::write(layouts.join("dev.kdl"), "layout { pane; }").unwrap();
    let mut config = yinz_config::config::Config::from_kdl_in(
        r#"keybinds { normal {
            bind "Alt a" { OverrideLayout { layout "compact"; name "n"; cwd "/tmp"; }; }
            bind "Alt b" { NewTab { layout "gone"; }; }
            bind "Alt c" { NewTab { layout "dev"; }; }
            bind "Alt d" { OverrideLayout { layout "dev"; name "n"; cwd "/tmp"; }; }
        }; }"#,
        None,
        Some(&layouts),
    )
    .unwrap();
    assert_eq!(config.unresolved_layouts().len(), 2);
    // An option of a later layer, which must not change where `dev` came from.
    config.options.layout_dir = Some(dir.path().join("other"));
    let mut resume = Resume {
        operation: "operation-1".into(),
        source_client: yinz_types::data::ClientId::new(1),
        cli_args: yinz_cli::args::CliArgs {
            config_dir: Some(dir.path().into()),
            ..Default::default()
        },
        config: config.clone(),
        layout_dir: Some(layouts.clone()),
        options: Default::default(),
        remote_host: None,
        target: SessionConnection {
            name: Some("session".into()),
            ..Default::default()
        },
    };
    let bytes = serde_json::to_vec(&resume).unwrap();
    for name in ["compact.kdl", "gone.kdl"] {
        std::fs::write(layouts.join(name), "layout { pane; }").unwrap();
    }
    let search = yinz_runtime::ConfigSearch::empty();
    let restored = Resume::decode(&bytes, &search).unwrap();
    assert_eq!(restored.config.keybinds, config.keybinds);

    resume.config.options.layout_dir = None;
    let bytes = serde_json::to_vec(&resume).unwrap();
    std::fs::remove_file(layouts.join("dev.kdl")).unwrap();
    let restored = Resume::decode(&bytes, &search).unwrap();
    assert_eq!(restored.config.unresolved_layouts().len(), 4);
}

#[test]
fn resume_rejects_symlinks_and_group_readable_files_before_consuming_them() {
    use std::os::unix::fs::{symlink, PermissionsExt};
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join(".yinz-client-resume-test");
    let real = directory.path().join("contents");
    std::fs::write(&real, "{}").unwrap();
    symlink(&real, &path).unwrap();
    assert!(resume_client(crate::test_support::test_paths(), &path).is_err());
    assert!(path.is_symlink());
    std::fs::remove_file(&path).unwrap();
    std::fs::write(&path, "{}").unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640)).unwrap();
    assert!(resume_client(crate::test_support::test_paths(), &path)
        .unwrap_err()
        .to_string()
        .contains("private"));
    assert!(path.exists());
}

#[test]
fn helper_output_limit_never_silently_truncates_a_reply() {
    let mut file = tempfile::tempfile().unwrap();
    file.write_all(b"12345").unwrap();
    assert!(read_bounded(file, 4).is_err());
}

#[test]
fn old_publication_reply_cannot_rearm_restart_after_rollback() {
    let mut updates = Updates::new(None);
    finished(
        &mut updates,
        "publish",
        ParticipantRequest::Publish {
            operation: "op".into(),
        },
    );
    poll(&mut updates, "publish").unwrap();
    finished(
        &mut updates,
        "rollback",
        ParticipantRequest::Rollback {
            operation: "op".into(),
            prepare_unconfirmed: false,
        },
    );
    poll(&mut updates, "rollback").unwrap();
    poll(&mut updates, "publish").unwrap();
    assert!(updates.published.is_none());
}

#[test]
fn lost_helper_acknowledgement_is_settled_before_later_rollback() {
    let mut updates = Updates::new(None);
    let executable = std::fs::canonicalize("/usr/bin/true").unwrap();
    updates.executable = Ok(executable.clone());
    finished(
        &mut updates,
        "publish",
        ParticipantRequest::Publish {
            operation: "old".into(),
        },
    );
    // No coordinator poll arrives. Starting the next helper still processes
    // the earlier local result in order, while retaining its cached response.
    updates.settle_previous().unwrap();
    finished(
        &mut updates,
        "rollback",
        ParticipantRequest::Rollback {
            operation: "old".into(),
            prepare_unconfirmed: false,
        },
    );
    poll(&mut updates, "rollback").unwrap();
    poll(&mut updates, "publish").unwrap();
    assert!(updates.published.is_none());
    finished(
        &mut updates,
        "new",
        ParticipantRequest::Publish {
            operation: "new".into(),
        },
    );
    poll(&mut updates, "new").unwrap();
    assert!(updates
        .validate_restart(
            "new",
            &executable,
            &SessionConnection {
                name: Some("session".into()),
                ..Default::default()
            }
        )
        .is_ok());
}

#[test]
fn ansi_admission_at_capacity_retains_the_last_unpolled_result() {
    let mut updates = Updates::new(None);
    updates.executable = Ok("/usr/bin/true".into());
    let request = ParticipantRequest::Status {
        operation: "op".into(),
    };
    for index in 1..MAX_REQUESTS {
        let token = index.to_string();
        finished(&mut updates, &token, request.clone());
        poll(&mut updates, &token).unwrap();
    }
    finished(&mut updates, "unpolled", request.clone());
    let launches = Updates::test_counts().1;
    assert_eq!(
        updates
            .handle("next", ClientRequest::Participant(request.clone()))
            .unwrap(),
        ClientReply::Pending
    );
    let expected = ClientReply::Participant(serde_json::json!({"phase": "published"}));
    assert_eq!(poll(&mut updates, "unpolled").unwrap(), expected);
    assert_eq!(
        updates
            .handle("unpolled", ClientRequest::Participant(request))
            .unwrap(),
        expected
    );
    assert_eq!(updates.jobs.len(), 2);
    assert_eq!(Updates::test_counts().1, launches + 1);
}

#[test]
fn acknowledged_failure_does_not_block_a_later_successfully_published_operation() {
    let mut updates = Updates::new(None);
    let executable = std::fs::canonicalize("/usr/bin/true").unwrap();
    updates.executable = Ok(executable.clone());
    let (sender, receiver) = mpsc::channel();
    sender
        .send(Err("prepare failed before publication".into()))
        .unwrap();
    updates.jobs.insert(
        (0, "failed".into()),
        Job {
            request: ParticipantRequest::Prepare {
                operation: "old".into(),
                release: serde_json::Value::Null,
            },
            result: None,
            replay: Replay::Evictable,
            receiver,
        },
    );
    assert!(poll(&mut updates, "failed").is_err());
    assert!(updates.published.is_none());
    finished(
        &mut updates,
        "new",
        ParticipantRequest::Publish {
            operation: "new".into(),
        },
    );
    poll(&mut updates, "new").unwrap();
    assert!(updates
        .validate_restart(
            "new",
            &executable,
            &SessionConnection {
                name: Some("session".into()),
                ..Default::default()
            }
        )
        .is_ok());
}

#[test]
fn inventory_reports_running_client_separately_from_installed_helper() {
    let mut inventory = serde_json::json!({"running_version":"new-helper", "installed_version":"new-helper",
            "capabilities": {"source_binary_sha256":"new-helper-hash"}});
    stamp_running_version(&mut inventory).unwrap();
    assert_eq!(inventory["running_version"], yinz_runtime::consts::VERSION);
    assert_eq!(inventory["installed_version"], "new-helper");
    assert_eq!(
        inventory["capabilities"]["source_binary_sha256"],
        serde_json::to_value(yinz_runtime::session_update::running_executable_digest().ok())
            .unwrap()
    );
    assert_ne!(
        inventory["capabilities"]["source_binary_sha256"],
        "new-helper-hash"
    );
}

#[test]
fn replacement_readiness_requires_advertised_server_protocol_and_is_sent_once() {
    let args = yinz_cli::args::CliArgs {
        update_resume: Some("operation".into()),
        update_source_client: Some(44),
        ..Default::default()
    };
    let mut config = crate::session_switch::LocalConfig::default();
    let mut sessions = crate::session_switch::Sessions::new(
        crate::test_support::test_paths(),
        None,
        "session".into(),
        &args,
        &mut config,
    );
    let os = crate::test_support::FakeClientOsApi::new();
    let ready = Request {
        token: "ready".into(),
        request: ClientRequest::Ready {
            operation: "operation".into(),
            source_client: yinz_types::data::ClientId::new(44),
        },
    };
    assert!(sessions.update(ready.clone()).0.is_err());
    sessions.set_update_protocol(PROTOCOL_VERSION);
    assert_eq!(
        sessions.update(ready.clone()).0.unwrap(),
        ClientReply::Pending
    );
    assert!(os.sent_messages().is_empty());
    sessions.update_rendered(&os);
    sessions.update_rendered(&os);
    assert_eq!(
        os.sent_messages(),
        vec![yinz_ipc::ipc::ClientToServerMsg::UpdateReply(Reply {
            token: "operation".into(),
            result: Ok(ClientReply::Resumed {
                operation: "operation".into(),
                source_client: yinz_types::data::ClientId::new(44),
            }),
        })]
    );
    assert_eq!(sessions.update(ready).0.unwrap(), ClientReply::Pending);
}

#[test]
fn installation_identity_survives_replacement_and_cleanup() {
    let directory = tempfile::tempdir().unwrap();
    let installed = directory.path().join("yinz");
    let displaced = directory.path().join("old-yinz");
    std::fs::write(&installed, b"old").unwrap();
    let cache = std::sync::OnceLock::new();
    let first = installation_path(&cache, || Ok(installed.clone())).unwrap();
    std::fs::rename(&installed, &displaced).unwrap();
    std::fs::write(&installed, b"new").unwrap();
    std::fs::remove_file(&displaced).unwrap();
    let next = installation_path(&cache, || Ok(displaced.clone())).unwrap();
    assert_eq!(first, next);
    assert_eq!(std::fs::read(next).unwrap(), b"new");
}

#[test]
fn source_chunk_helper_input_batches_writes_and_preserves_the_request() {
    #[derive(Default)]
    struct Writes {
        bytes: Vec<u8>,
        calls: usize,
    }
    impl Write for Writes {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.calls += 1;
            self.bytes.extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let invocation = ParticipantInvocation {
        executable: "/fixture/yinz".into(),
        data_dir: Some("/fixture/data".into()),
        request: ParticipantRequest::SourceChunk {
            operation: "operation".into(),
            artifact: SourceArtifact {
                target: "x86_64-unknown-linux-gnu".into(),
                sha256: "a".repeat(64),
                binary_sha256: "b".repeat(64),
                size: 65536,
            },
            offset: 0,
            bytes: (0..65536).map(|i| (i % 256) as u8).collect(),
        },
    };
    let mut output = Writes::default();
    write_participant_input(&mut output, &invocation).unwrap();
    let decoded: ParticipantInvocation = serde_json::from_slice(&output.bytes).unwrap();
    assert_eq!(decoded.executable, invocation.executable);
    assert_eq!(decoded.data_dir, invocation.data_dir);
    assert_eq!(decoded.request, invocation.request);
    // A full chunk must use block writes. Direct serde_json serialization makes
    // over 100,000 tiny file writes per chunk, dominating real source transfers.
    assert!(
        output.calls <= 64,
        "{} writes for {} bytes",
        output.calls,
        output.bytes.len()
    );
}

#[test]
fn participant_input_flush_failure_is_reported_before_launch() {
    struct BrokenFlush;
    impl Write for BrokenFlush {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Err(std::io::Error::other("fixture flush failure"))
        }
    }
    let invocation = ParticipantInvocation {
        executable: "/fixture/yinz".into(),
        data_dir: None,
        request: ParticipantRequest::Inventory,
    };
    let error = write_participant_input(BrokenFlush, &invocation).unwrap_err();
    assert!(format!("{error:#}").contains("fixture flush failure"));
}

fn scoped_reply(
    updates: &mut Updates,
    owner: u64,
    token: &str,
    request: ClientRequest,
) -> Result<ClientReply, String> {
    let mut reply = None;
    updates
        .reply_to(
            owner,
            Request {
                token: token.into(),
                request,
            },
            |wire| {
                assert_eq!(wire.token, token);
                reply = Some(wire.result);
                Ok(())
            },
        )
        .unwrap();
    reply.unwrap()
}

#[test]
fn capacity_preserves_undelivered_results_and_replay_after_failed_admission() {
    let mut updates = Updates::new(None);
    let request = ParticipantRequest::Publish {
        operation: "original".into(),
    };
    let mut workers = Vec::new();
    for id in 0..MAX_REQUESTS {
        let (tx, receiver) = mpsc::channel();
        updates.jobs.insert(
            (id as u64, "job".into()),
            Job {
                request: request.clone(),
                receiver,
                result: None,
                replay: Replay::AwaitingDelivery,
            },
        );
        workers.push(tx);
    }
    let pending_worker = workers.pop().unwrap();
    for (index, worker) in workers.into_iter().enumerate() {
        worker
            .send(if index == 1 {
                Err("fixture failure".into())
            } else {
                Ok(serde_json::json!(index))
            })
            .unwrap();
    }
    let poll = || ClientRequest::Poll {
        token: "job".into(),
    };
    let retry = || ClientRequest::Participant(request.clone());
    let next = || {
        ClientRequest::Participant(ParticipantRequest::Status {
            operation: "next".into(),
        })
    };
    let (_, launches) = Updates::test_counts();
    let observed = scoped_reply(&mut updates, 0, "first-poll", poll());
    assert_eq!(observed, Ok(ClientReply::Participant(serde_json::json!(0))));
    assert!(scoped_reply(&mut updates, 0, "next", next())
        .unwrap_err()
        .contains("still running"));
    assert_eq!(
        scoped_reply(&mut updates, 0, "poll-again", poll()),
        observed
    );
    assert_eq!(scoped_reply(&mut updates, 0, "job", retry()), observed);

    pending_worker.send(Ok(serde_json::Value::Null)).unwrap();
    let new_owner = MAX_REQUESTS as u64;
    assert!(scoped_reply(&mut updates, new_owner, "new", next())
        .unwrap_err()
        .contains("too many"));
    // Neither a conflicting payload nor a failed terminal write observes owner 1's result.
    assert!(scoped_reply(&mut updates, 1, "job", next())
        .unwrap_err()
        .contains("different request"));
    updates
        .reply_to(
            1,
            Request {
                token: "first".into(),
                request: poll(),
            },
            |reply| {
                assert_eq!(reply.result.unwrap_err(), "fixture failure");
                Err(anyhow!("closed"))
            },
        )
        .unwrap_err();
    assert!(scoped_reply(&mut updates, 1, "next", next())
        .unwrap_err()
        .contains("too many"));
    assert_eq!(
        scoped_reply(&mut updates, 1, "job", retry()).unwrap_err(),
        "fixture failure"
    );
    assert!(scoped_reply(&mut updates, 1, "job", next())
        .unwrap_err()
        .contains("different request"));
    assert_eq!(updates.jobs.len(), MAX_REQUESTS);
    assert_eq!(Updates::test_counts().1, launches);

    // A delivered failure frees a slot only for its owner's next accepted job.
    updates.executable = Ok("/usr/bin/true".into());
    assert_eq!(
        scoped_reply(&mut updates, 1, "next", next()),
        Ok(ClientReply::Pending)
    );
    assert_eq!(updates.jobs.len(), MAX_REQUESTS);
    assert!(scoped_reply(&mut updates, 1, "expired", poll())
        .unwrap_err()
        .contains("unknown"));
    assert_eq!(scoped_reply(&mut updates, 0, "job", retry()), observed);
    assert_eq!(Updates::test_counts().1, launches + 1);
}

#[test]
fn retiring_an_owner_keeps_its_running_publication_until_applied() {
    let mut updates = Updates::new(None);
    let (tx, receiver) = mpsc::channel();
    updates.jobs.insert(
        (8, "publish".into()),
        Job {
            request: ParticipantRequest::Publish {
                operation: "orphan".into(),
            },
            receiver,
            result: None,
            replay: Replay::AwaitingDelivery,
        },
    );
    updates.retire(8);
    assert!(updates.settle_previous().is_err());
    tx.send(Ok(serde_json::Value::Null)).unwrap();
    updates.settle_previous().unwrap();
    assert_eq!(updates.published.as_deref(), Some("orphan"));
    assert!(updates.jobs.is_empty());
    updates.published = None;
    updates.settle_previous().unwrap();
    assert!(updates.published.is_none());
}

#[test]
fn ansi_update_paths_refuse_native_restart_and_launch() {
    let args = yinz_cli::args::CliArgs::default();
    let mut config = crate::session_switch::LocalConfig::default();
    let mut sessions = crate::session_switch::Sessions::new(
        crate::test_support::test_paths(),
        None,
        "session".into(),
        &args,
        &mut config,
    );
    let restart = Request {
        token: "restart".into(),
        request: ClientRequest::Restart {
            operation: "operation".into(),
            source_client: yinz_types::data::ClientId::new(3),
            executable: "/usr/bin/true".into(),
            target: SessionConnection {
                name: Some("session".into()),
                ..Default::default()
            },
            native: Some(NativeRestart::default()),
        },
    };
    let (reply, restart) = sessions.update(restart);
    let error = reply.unwrap_err().to_string();
    assert!(error.contains("native restart"), "{error}");
    assert!(
        restart.is_none(),
        "an ANSI client must never exec for a native restart"
    );
    let launch = ClientRequest::NativeLaunch {
        operation: "operation".into(),
        source_client: yinz_types::data::ClientId::new(3),
        grant: NativeGrant {
            revision: NATIVE_RESUME_REVISION,
            operation: "operation".into(),
            source_client: yinz_types::data::ClientId::new(3),
            claim: NativeClaim {
                attempt: uuid::Uuid::new_v4(),
                generation: 1,
                destination: yinz_types::session_update::ServerIdentity {
                    server_pid: 1,
                    server_instance: "destination".into(),
                },
            },
        },
    };
    let mut updates = Updates::new(None);
    let error = updates.handle("launch", launch).unwrap_err().to_string();
    assert!(error.contains("native launch"), "{error}");
}
