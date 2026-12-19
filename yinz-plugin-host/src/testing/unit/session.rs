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
    let mut case = failed(
        "early exit".into(),
        PluginTestKind::Integration,
        anyhow!("assertion"),
    );
    case.error = Some("assertion".repeat(OUTPUT_LIMIT));
    case.output = "case output".repeat(OUTPUT_LIMIT);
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
fn locations_preserve_paths_and_confine_targets() {
    let root = tempfile::tempdir().unwrap();
    let entry = root.path().join("case.test.scm");
    fs::write(&entry, "").unwrap();
    let loader = super::super::steel::Sources {
        entry: entry.clone(),
        root: root.path().canonicalize().unwrap(),
    };
    let entry_url = url::Url::from_file_path(entry.canonicalize().unwrap()).unwrap();
    let controller = Controller::new(root.path().to_owned(), vec![]);
    for builtin in yinz_runtime::builtins::registrations() {
        let target = format!("yinz:{}", builtin.tag);
        assert_eq!(controller.location(&target, &loader).unwrap(), target);
    }
    for name in [
        "space here",
        "日本語",
        "hash#",
        "query?",
        "%23",
        "%2523",
        "reader 日本 #?%23%2523",
    ] {
        let path = root.path().join(format!("{name}.scm"));
        fs::write(&path, "").unwrap();
        let path = path.canonicalize().unwrap();
        let url = url::Url::from_file_path(&path).unwrap();
        for target in [
            url.to_string(),
            format!("./{}", url.path().rsplit('/').next().unwrap()),
        ] {
            let resolved = controller.location(&target, &loader).unwrap();
            assert_eq!(resolved, url.as_str());
            assert_eq!(
                yinz_runtime::plugin_location::parse_plugin_location(&resolved, None).unwrap(),
                yinz_types::input::layout::RunPluginLocation::File(path.clone())
            );
        }
    }
    for name in ["other.wasm", "other.txt"] {
        fs::write(root.path().join(name), "").unwrap();
    }
    let outside = tempfile::tempdir().unwrap();
    let external = outside.path().join("external.scm");
    fs::write(&external, "").unwrap();
    std::os::unix::fs::symlink(&external, root.path().join("escape.scm")).unwrap();
    let external = url::Url::from_file_path(external).unwrap();
    for target in [
        "yinz:missing",
        "yinz:file-finder?x",
        "yinz:file-finder#x",
        "file-finder",
        "../outside.scm",
        "./escape.scm",
        "https://example.com/plugin.scm",
        "./other.wasm",
        "./other.txt",
        "./case.test.scm?x",
        "./case.test.scm#x",
        "yinz:plugin",
    ]
    .into_iter()
    .map(str::to_owned)
    .chain([
        format!("{}?x", entry_url),
        format!("{}#x", entry_url),
        entry_url.make_relative(&external).unwrap(),
        external.to_string(),
    ]) {
        assert!(controller.location(&target, &loader).is_err(), "{target}");
    }
}

#[test]
fn copied_plugins_cannot_follow_a_replaced_disposable_home() {
    let root = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("main.scm"), "(void)").unwrap();
    let mut source =
        yinz_steel::modules::SourceRoot::file(&root.path().join("main.scm"), None).unwrap();
    std::os::unix::fs::symlink(outside.path(), root.path().join("home")).unwrap();
    let controller = Controller::new(root.path().to_owned(), vec![]);
    assert!(controller.copy_plugin(&mut source, "copy").is_err());
    assert!(!outside.path().join("copy").exists());
}

#[test]
fn copied_plugins_keep_their_root_and_reject_unconfined_descriptors() {
    use std::os::unix::{ffi::OsStrExt, fs::symlink};
    use yinz_types::input::git_plugin::{GitPlugin, GitRevision};

    let root = tempfile::tempdir().unwrap();
    let root = root.path().canonicalize().unwrap();
    let home = root.join("home");
    fs::create_dir(&home).unwrap();
    fs::create_dir(root.join("src")).unwrap();
    fs::write(root.join("src/main.scm"), "(require \"../shared.scm\")").unwrap();
    fs::write(root.join("shared.scm"), "(provide value) (define value 42)").unwrap();
    let loader = super::super::steel::Sources {
        entry: root.join("src/main.scm"),
        root: root.clone(),
    };
    let mut source = yinz_steel::modules::SourceRoot::file(&loader.entry, Some(&root)).unwrap();
    let controller = Controller::new(root.clone(), vec![]);
    let copied = controller
        .copy_plugin(&mut source, "日本 copy #?%23")
        .unwrap();
    let plugin = yinz_runtime::plugin_location::git_plugin_from_descriptor(&copied).unwrap();
    let repository = home.join("日本 copy #?%23");
    assert_eq!(plugin.repo, repository.to_str().unwrap());
    assert_eq!(plugin.entrypoint, Path::new("src/main.scm"));
    assert_eq!(plugin.revision, None);
    assert_eq!(controller.location(&copied, &loader).unwrap(), copied);
    assert_eq!(
        fs::read_to_string(repository.join("shared.scm")).unwrap(),
        fs::read_to_string(root.join("shared.scm")).unwrap()
    );

    fs::create_dir(home.join("src")).unwrap();
    fs::write(home.join("src/main.scm"), "").unwrap();
    fs::create_dir_all(root.join("home-sibling/src")).unwrap();
    fs::write(root.join("home-sibling/src/main.scm"), "").unwrap();
    fs::create_dir(repository.join("directory.scm")).unwrap();
    fs::write(repository.join("other.txt"), "").unwrap();
    symlink(&repository, home.join("internal-link")).unwrap();
    symlink(&root, home.join("external-link")).unwrap();
    symlink(
        repository.join("src/main.scm"),
        repository.join("internal.scm"),
    )
    .unwrap();
    symlink(root.join("src/main.scm"), repository.join("external.scm")).unwrap();
    let fifo = repository.join("pipe.scm");
    let fifo = std::ffi::CString::new(fifo.as_os_str().as_bytes()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
    for repo in [
        home.clone(),
        root.clone(),
        root.join("home-sibling"),
        home.join("internal-link"),
        home.join("external-link"),
        home.join("../home-sibling"),
        home.join("missing/../日本 copy #?%23"),
        PathBuf::from("./relative"),
        PathBuf::from("https://example.com/plugins.git"),
    ] {
        let descriptor = GitPlugin {
            repo: repo.to_str().unwrap().to_owned(),
            entrypoint: "src/main.scm".into(),
            revision: None,
        }
        .descriptor();
        assert!(
            controller.location(&descriptor, &loader).is_err(),
            "{descriptor}"
        );
    }
    for entrypoint in [
        "../shared.scm",
        "/main.scm",
        "directory.scm",
        "pipe.scm",
        "internal.scm",
        "external.scm",
        "other.txt",
        "missing.scm",
    ] {
        let descriptor = GitPlugin {
            entrypoint: entrypoint.into(),
            ..plugin.clone()
        }
        .descriptor();
        assert!(
            controller.location(&descriptor, &loader).is_err(),
            "{descriptor}"
        );
    }
    let pinned = GitPlugin {
        revision: Some(GitRevision::Branch("main".into())),
        ..plugin
    }
    .descriptor();
    assert!(controller.location(&pinned, &loader).is_err());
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
    let entry = session.root().join("case.test.scm");
    fs::write(&entry, "").unwrap();
    let loader = super::super::steel::Sources {
        entry: entry.clone(),
        root: session.root().canonicalize().unwrap(),
    };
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
    let entry = session.root().join("case.test.scm");
    fs::write(&entry, "").unwrap();
    let loader = super::super::steel::Sources {
        entry,
        root: session.root().canonicalize().unwrap(),
    };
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
    let entry = session.root().join("case.test.scm");
    fs::write(&entry, "").unwrap();
    let loader = super::super::steel::Sources {
        entry: entry.clone(),
        root: session.root().canonicalize().unwrap(),
    };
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
fn manifest_location_and_server_reread_preserve_the_ceiling() {
    let mut session = OwnedSession::new(crate::testing::fixture_data().path(), Some(&[])).unwrap();
    let root = session.root().canonicalize().unwrap();
    let suite = root.join("$TERM #?%23");
    fs::create_dir(&suite).unwrap();
    let entry = suite.join("case.integration.test.scm");
    fs::write(&entry, "").unwrap();
    let loader = super::super::steel::Sources {
        entry,
        root: root.clone(),
    };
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
