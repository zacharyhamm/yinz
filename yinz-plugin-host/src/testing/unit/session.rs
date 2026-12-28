use super::*;

#[test]
fn provider_environment_and_command_fixtures_are_isolated_and_replaceable() {
    let root = tempfile::tempdir().unwrap();
    fs::create_dir(root.path().join("fixtures")).unwrap();
    let mut command = Command::new("/usr/bin/true");
    environment(&mut command, root.path());
    let vars: BTreeMap<_, _> = command.get_envs().collect();
    for (key, suffix) in [
        ("CODEX_HOME", "home/.codex"),
        ("CLAUDE_CONFIG_DIR", "home/.claude"),
    ] {
        assert_eq!(
            vars[std::ffi::OsStr::new(key)],
            Some(root.path().join(suffix).as_os_str())
        );
    }
    let run = || {
        let mut command = Command::new("codex");
        environment(&mut command, root.path());
        command.output().unwrap()
    };
    write_fixture_command(root.path(), "codex", "exit 1").unwrap();
    assert_eq!(run().status.code(), Some(1));
    write_fixture_command(root.path(), "codex", "printf fixture-codex").unwrap();
    let output = run();
    assert!(output.status.success());
    assert_eq!(output.stdout, b"fixture-codex");
}

#[test]
fn bounded_post_shutdown_diagnostics_keep_the_owned_pid() {
    let root = tempfile::tempdir().unwrap();
    let child = Command::new("/usr/bin/true").spawn().unwrap();
    let mut session = OwnedSession {
        root,
        child,
        stopped: false,
    };
    session.child.wait().unwrap();
    fs::write(session.root().join("server.log"), "λ".repeat(OUTPUT_LIMIT)).unwrap();
    fs::write(
        session.root().join("diagnostics"),
        format!("{}\npost-shutdown evidence\n", "x".repeat(OUTPUT_LIMIT)),
    )
    .unwrap();
    let mut case = PluginTestResult {
        name: "early exit".into(),
        kind: PluginTestKind::Integration,
        status: "failed".into(),
        duration_ms: 0,
        error: Some("assertion".repeat(OUTPUT_LIMIT)),
        output: "case output".repeat(OUTPUT_LIMIT),
    };
    session.finish(&mut case, None, &AtomicBool::new(false));
    let error = case.error.unwrap();
    assert!(error.len() <= OUTPUT_LIMIT && error.starts_with("assertion"));
    assert!(
        error.contains("unexpectedly") && error.contains("exit status: 0"),
        "{error}"
    );
    session.shutdown(&AtomicBool::new(false)).unwrap();
    assert!(session.stopped);
    assert!(session.child.try_wait().unwrap().is_some());
    let output = case.output;
    assert!(output.len() <= OUTPUT_LIMIT);
    assert!(output.contains("post-shutdown evidence"));
    assert!(output.ends_with(&format!("owned server pid: {}\n", session.child.id())));
}

/// A server that never exits by itself, so a shutdown limit only sets how long a test waits.
fn stuck_session() -> OwnedSession {
    OwnedSession {
        root: tempfile::tempdir().unwrap(),
        child: Command::new("/bin/sh")
            .args(["-c", "read release"])
            .process_group(0)
            .stdin(Stdio::piped())
            .spawn()
            .unwrap(),
        stopped: false,
    }
}

fn assert_killed(session: &mut OwnedSession) {
    assert!(session.stopped);
    let status = session.child.try_wait().unwrap().unwrap();
    assert_eq!(
        std::os::unix::process::ExitStatusExt::signal(&status),
        Some(nix::libc::SIGKILL)
    );
}

// Far longer than the limit a test expects to apply, so using the wrong one is unmistakable.
const UNUSED_LIMIT: Duration = Duration::from_secs(600);

#[test]
fn shutdown_reaps_the_child_even_when_ipc_connection_fails() {
    let mut session = stuck_session();
    let limits = ShutdownLimits {
        normal: Duration::from_millis(100),
        cancelled: Duration::from_millis(1),
    };
    let error = session
        .shutdown_within(limits, &AtomicBool::new(false))
        .unwrap_err();
    let error = format!("{error:#}");
    assert!(
        error.contains("did not shut down within 100ms;")
            && error.contains("shutdown IPC: connect to owned test session"),
        "{error}"
    );
    assert_killed(&mut session);
    assert!(session.root().exists());
    assert!(session.diagnostics().contains("owned server pid:"));
}

#[test]
fn shutdown_after_cancellation_uses_the_short_limit() {
    let mut session = stuck_session();
    let limits = ShutdownLimits {
        normal: UNUSED_LIMIT,
        cancelled: Duration::from_millis(100),
    };
    let started = Instant::now();
    let error = session
        .shutdown_within(limits, &AtomicBool::new(true))
        .unwrap_err();
    assert!(started.elapsed() >= limits.cancelled);
    let error = format!("{error:#}");
    assert!(
        error.contains("did not shut down within 100ms of cancellation;"),
        "{error}"
    );
    assert_killed(&mut session);
}

#[test]
fn cancellation_during_shutdown_starts_the_short_limit() {
    let mut session = stuck_session();
    let limits = ShutdownLimits {
        normal: UNUSED_LIMIT,
        cancelled: Duration::from_millis(100),
    };
    let cancel = AtomicBool::new(false);
    let (error, waited) = std::thread::scope(|scope| {
        let shutdown = scope.spawn(|| session.shutdown_within(limits, &cancel).unwrap_err());
        // Outlasts the short limit, which must not run before the cancellation. A slow start of
        // the other thread only turns this into the cancelled-first case, which also passes.
        std::thread::sleep(limits.cancelled * 2);
        assert!(!shutdown.is_finished(), "killed before the cancellation");
        let cancelled = Instant::now();
        cancel.store(true, Ordering::Release);
        (shutdown.join().unwrap(), cancelled.elapsed())
    });
    assert!(waited >= limits.cancelled, "{waited:?}");
    let error = format!("{error:#}");
    assert!(
        error.contains("did not shut down within 100ms of cancellation;"),
        "{error}"
    );
    assert_killed(&mut session);
}

#[test]
fn cancellation_never_extends_the_normal_limit() {
    let mut session = stuck_session();
    let limits = ShutdownLimits {
        normal: Duration::from_millis(100),
        cancelled: UNUSED_LIMIT,
    };
    let error = session
        .shutdown_within(limits, &AtomicBool::new(true))
        .unwrap_err();
    let error = format!("{error:#}");
    assert!(error.contains("did not shut down within 100ms;"), "{error}");
    assert_killed(&mut session);
}

#[test]
fn raw_actions_cannot_launch_or_reconfigure() {
    let root = tempfile::tempdir().unwrap();
    let mut controller = Controller::new(root.path().to_owned(), vec![]);
    for action in [
        "LaunchPlugin \"yinz:file-finder\"",
        "StartOrReloadPlugin \"yinz:file-finder\"",
        "Reconfigure \"load_plugins {}\"",
        "NewPane { command \"/usr/bin/true\"; }",
        "NewPane cwd=\"/tmp\"",
    ] {
        let error = controller.actions(action).unwrap_err().to_string();
        assert!(
            error.contains("unsupported test action") || error.contains("cannot supply"),
            "{error}"
        );
    }
}

#[test]
fn disposable_sessions_do_not_schedule_durable_metadata_checkpoints() {
    let mut session = OwnedSession::new(crate::testing::fixture_data().path(), None).unwrap();
    let loader = NativePaths(session.root().to_owned());
    let mut controller = Controller::new(session.root().to_owned(), vec![]);
    controller.call("start", json!({}), &loader).unwrap();
    session.shutdown(&AtomicBool::new(false)).unwrap();
    let diagnostics = session.diagnostics();
    assert!(
        diagnostics.contains("background jobs received Exit"),
        "{diagnostics}"
    );
    assert!(
        !diagnostics.contains("aborting checkpoint task"),
        "disposable servers must not wait for durable checkpoint IO: {diagnostics}"
    );
}

#[test]
fn test_agent_requests_reject_remote_spawn_and_launch_before_forwarding() {
    use yinz_types::agent::{control::AgentRequest, launch::LaunchRequest};
    let mut session = OwnedSession::new(crate::testing::fixture_data().path(), None).unwrap();
    let loader = NativePaths(session.root().to_owned());
    let mut controller =
        Controller::new(session.root().to_owned(), vec![PermissionType::RunCommands]);
    controller.call("start", json!({}), &loader).unwrap();
    let support = controller
        .call("agent", json!(AgentRequest::LaunchSupport), &loader)
        .unwrap();
    let response = controller
        .agent_requests
        .remove(&support.as_u64().unwrap())
        .unwrap()
        .recv_timeout(Duration::from_secs(30))
        .unwrap()
        .unwrap();
    let server = response["server_instance"].as_str().unwrap();
    let request = LaunchRequest {
        placement: Default::default(),
        spec: Default::default(),
        cwd: None,
        project: None,
        remote_host: Some("outside-owned-session".into()),
        new_project: None,
        metadata: Default::default(),
    };
    for remote in [
        AgentRequest::Spawn {
            placement: request.placement.clone(),
            spec: request.spec.clone(),
            cwd: None,
            project: None,
            remote_host: request.remote_host.clone(),
        },
        AgentRequest::Launch {
            launch_id: format!("{server}.remote"),
            request: request.clone(),
        },
    ] {
        let error = controller
            .call("agent", json!(remote), &loader)
            .unwrap_err();
        assert!(error
            .to_string()
            .contains("test agent spawning is limited to the owned local session"));
        assert!(controller.agent_requests.is_empty());
    }
    let local = AgentRequest::Launch {
        launch_id: format!("{server}.local"),
        request: LaunchRequest {
            remote_host: None,
            ..request
        },
    };
    let id = controller.call("agent", json!(local), &loader).unwrap();
    // An invalid provider spec is rejected by the server, proving the local request was forwarded.
    let response = controller
        .agent_requests
        .remove(&id.as_u64().unwrap())
        .unwrap()
        .recv_timeout(Duration::from_secs(30))
        .unwrap()
        .unwrap();
    assert_eq!(response["launch"]["outcome"], "rejected");
    session.shutdown(&AtomicBool::new(false)).unwrap();
}

#[test]
fn connected_cli_fixture_reaches_the_owned_session() {
    let mut session = OwnedSession::new(crate::testing::fixture_data().path(), None).unwrap();
    let loader = NativePaths(session.root().to_owned());
    let mut controller =
        Controller::new(session.root().to_owned(), vec![PermissionType::RunCommands]);
    let binary = binary().unwrap().to_string_lossy().replace('\'', "'\\''");
    controller.call("fixture", json!({"files": {}, "commands": {
        "connected-cli": format!(r#"exec '{binary}' --session plugin-test action list-panes --json"#)
    }}), &loader).unwrap();
    controller.call("start", json!({}), &loader).unwrap();
    let mut command = Command::new(session.root().join("fixtures/connected-cli"));
    environment(&mut command, session.root());
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "stderr: {}\n{}",
        String::from_utf8_lossy(&output.stderr),
        session.diagnostics()
    );
    let panes: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(!panes.as_array().unwrap().is_empty(), "{panes}");
    session.shutdown(&AtomicBool::new(false)).unwrap();
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn disposable_sessions_accept_declared_workers_without_expanding_permissions() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let path = root.join("plugin.kdl");
    yinz_test_support::write_warm_script(&root.join("peer"), "exit 0");
    fs::write(
        &path,
        r#"runner "exec"
command "./peer"
workers "first" "second"
permissions "ReadApplicationState"
"#,
    )
    .unwrap();
    let runners = TestRunners::default();
    assert!(runners
        .prepare(read_manifest(path.clone()).unwrap(), Some(&[]))
        .is_err());
    let prepared = runners
        .prepare(
            read_manifest(path.clone()).unwrap(),
            Some(&[PermissionType::ReadApplicationState]),
        )
        .unwrap();
    assert_eq!(
        prepared.url,
        url::Url::from_file_path(path).unwrap().as_str()
    );
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn manifest_location_and_server_reread_preserve_the_ceiling() {
    let mut session = OwnedSession::new(crate::testing::fixture_data().path(), Some(&[])).unwrap();
    let root = session.root().canonicalize().unwrap();
    let suite = root.join("$TERM #?%23");
    fs::create_dir(&suite).unwrap();
    let loader = NativePaths(suite.to_owned());
    let path = suite.join("plugin.kdl");
    fs::copy(
        std::env::var_os("YINZ_TEST_V1_RUNNER").unwrap(),
        suite.join("peer"),
    )
    .unwrap();
    let source = "runner \"exec\"\ncommand \"./peer\" \"manifest-pane\" \"probe\"\n";
    fs::write(&path, source).unwrap();
    let mut controller = Controller::new(root.clone(), vec![PermissionType::RunCommands]);
    controller.manifest = Some(Ok(TestRunners::default()
        .prepare(read_manifest(path.clone()).unwrap(), Some(&[]))
        .unwrap()));
    let url = url::Url::from_file_path(&path).unwrap().to_string();
    for target in ["./plugin.kdl", &url] {
        let location = controller.location(target, &loader).unwrap();
        controller.grant(&location).unwrap();
        let quoted = quote(&location);
        let doc: kdl::KdlDocument = format!("LaunchPlugin {quoted} {{}}").parse().unwrap();
        let Action::LaunchPlugin { plugin, .. } =
            yinz_config::kdl::action::from_kdl((&doc.nodes()[0], &Default::default())).unwrap()
        else {
            panic!("expected LaunchPlugin")
        };
        let config = yinz_config::config::Config::from_kdl(
            &format!("load_plugins clear-defaults=true {{ {quoted} {{}}; }}"),
            None,
        )
        .unwrap();
        assert_eq!(config.background_plugins.len(), 1);
        for request in [&plugin, config.background_plugins.first().unwrap()] {
            let run = request.get_run_plugin().unwrap();
            assert_eq!(
                run.location,
                yinz_types::input::layout::RunPluginLocation::File(path.clone())
            );
            assert_eq!(run.declared_path.as_ref(), Some(&path));
        }
    }
    for target in [
        "./plugin.kdl?query",
        "./plugin.kdl#frag",
        "plugin.kdl",
        "../plugin.kdl",
        "../demo/plugin.kdl",
        "./nested/plugin.kdl",
        "file://elsewhere/plugin.kdl",
    ] {
        let error = controller
            .location(target, &loader)
            .unwrap_err()
            .to_string();
        for hint in [
            "beside plugin.kdl",
            "./plugin.kdl",
            "exact canonical file URL",
        ] {
            assert!(error.contains(hint), "{target}: {error}");
        }
    }
    assert!(!root
        .join("cache")
        .join(session.child.id().to_string())
        .join("cache/permissions.kdl")
        .exists());
    fs::rename(&path, suite.join("real")).unwrap();
    std::os::unix::fs::symlink("real", &path).unwrap();
    assert!(controller.location("./plugin.kdl", &loader).is_err());
    fs::remove_file(&path).unwrap();
    fs::write(&path, format!("{source}permissions \"RunCommands\"\n")).unwrap();
    controller.call("start", json!({}), &loader).unwrap();
    let result = controller.call(
        "load",
        json!({"path":"./plugin.kdl","headless":true}),
        &loader,
    );
    let end = Instant::now() + Duration::from_secs(15);
    while !session.diagnostics().contains("manifest grants exceed")
        && !format!("{result:?}").contains("manifest grants exceed")
    {
        assert!(Instant::now() < end, "{result:?} {}", session.diagnostics());
        controller.collect(true).unwrap();
    }
    session.shutdown(&AtomicBool::new(false)).unwrap();
    assert!(!suite.join("calls").exists());
}

#[test]
fn zero_exit_before_owned_shutdown_fails_a_passing_case() {
    let mut session = OwnedSession {
        root: tempfile::tempdir().unwrap(),
        child: Command::new("/usr/bin/true").spawn().unwrap(),
        stopped: false,
    };
    session.child.wait().unwrap();
    let mut case = PluginTestResult {
        name: "finished".into(),
        kind: PluginTestKind::Integration,
        status: "passed".into(),
        duration_ms: 0,
        error: None,
        output: String::new(),
    };
    session.finish(&mut case, None, &AtomicBool::new(false));
    assert_eq!(case.status, "failed");
    assert!(case.error.unwrap().contains("exit status: 0"));
    assert!(case.output.contains("owned server pid:"));
}
