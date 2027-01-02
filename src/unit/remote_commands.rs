use super::*;
use clap::Parser;

fn parse(args: &[&str]) -> CliArgs {
    CliArgs::try_parse_from(args).unwrap()
}

#[test]
fn remote_is_global_and_routes_each_live_command_family() {
    // Clap's complete command tree requires more stack than a default test thread.
    std::thread::Builder::new()
        .stack_size(8 * 1024 * 1024)
        .spawn(|| {
            for (tail, expected) in [
                (vec!["action", "query-tab-names"], Route::Session),
                (vec!["agent", "list"], Route::Session),
                (vec!["data", "catalog"], Route::Session),
                (vec!["events"], Route::Session),
                (vec!["subscribe", "--pane-id", "1"], Route::Session),
                (vec!["watch", "work"], Route::Session),
                (vec!["plugins", "list", "--running"], Route::Host),
                (vec!["plugins", "log", "plugin_1"], Route::Host),
                (vec!["plugins", "keys"], Route::Host),
                (vec!["plugins", "keys", "Ctrl y"], Route::Host),
                (vec!["plugins", "call", "pr.open", "{}"], Route::Host),
                (vec!["list-sessions"], Route::Host),
                (vec!["kill-session", "work"], Route::Host),
                (vec!["delete-session", "work", "--force"], Route::Host),
                (vec!["kill-all-sessions", "--yes"], Route::Host),
                (vec!["delete-all-sessions", "--yes"], Route::Host),
                (vec!["attach", "work"], Route::Attach),
                (vec!["terminal", "demo"], Route::Terminal),
                (vec!["terminal", "demo", "--create"], Route::Terminal),
                (vec!["terminal"], Route::Terminal),
                (vec!["plugins", "dir"], Route::Local),
                (vec!["hooks", "status"], Route::Local),
                (vec!["data", "index-archive"], Route::Local),
                (vec!["skills", "list"], Route::Local),
                (vec!["update"], Route::Local),
                (vec!["web", "status"], Route::Local),
                (
                    vec![
                        "remote-relay",
                        "--client-version=test",
                        "--contract-version=1",
                        "--bootstrap-version=3",
                        "--client-fingerprint=test",
                        "work",
                    ],
                    Route::Local,
                ),
                (
                    vec![
                        "remote-tunnel",
                        "--relay",
                        "192.0.2.1:4433",
                        "--relay-fingerprint",
                        "00",
                        "--socket",
                        "/tmp/tunnel.sock",
                    ],
                    Route::Local,
                ),
            ] {
                let before: Vec<_> = ["yinz", "--remote", "host"]
                    .into_iter()
                    .chain(tail.iter().copied())
                    .collect();
                let after: Vec<_> = ["yinz"]
                    .into_iter()
                    .chain(tail.iter().copied())
                    .chain(["--remote", "host"])
                    .collect();
                for args in [before, after] {
                    let opts = parse(&args);
                    assert_eq!(opts.remote.as_deref(), Some("host"), "{args:?}");
                    assert_eq!(route(opts.command.as_ref()), expected, "{args:?}");
                }
            }
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn yinz_open_is_local_and_leaves_a_later_remote_option_to_the_app() {
    // See the stack size above.
    std::thread::Builder::new()
        .stack_size(8 * 1024 * 1024)
        .spawn(|| {
            let before = parse(&["yinz", "--remote", "host", "open", "gedit"]);
            assert_eq!(before.remote.as_deref(), Some("host"));
            assert_eq!(route(before.command.as_ref()), Route::Local);
            let after = parse(&["yinz", "open", "gedit", "--remote", "host"]);
            assert_eq!(after.remote, None);
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn remote_selection_never_uses_local_session_context() {
    let names = || vec![SessionName::new("one"), SessionName::new("two")];
    assert_eq!(
        select_name(Some("explicit"), names(), "host")
            .unwrap()
            .as_str(),
        "explicit"
    );
    assert_eq!(
        select_name(None, vec!["only".into()], "host")
            .unwrap()
            .as_str(),
        "only"
    );
    assert!(select_name(None, vec![], "host")
        .unwrap_err()
        .to_string()
        .contains("No active"));
    assert!(select_name(None, names(), "host")
        .unwrap_err()
        .to_string()
        .contains("one, two"));
    assert!(select_name(Some("../bad"), names(), "host").is_err());
}

#[test]
fn remote_helper_rejects_incompatible_and_non_host_requests_before_dispatch() {
    for (contract, command) in [
        (CLIENT_SERVER_CONTRACT_VERSION + 1, None),
        (
            CLIENT_SERVER_CONTRACT_VERSION,
            Some(Command::Data(yinz_cli::args::Data::Catalog {
                namespace: None,
            })),
        ),
    ] {
        let request = Request {
            version: VERSION.into(),
            contract,
            bootstrap: REMOTE_BOOTSTRAP_VERSION,
            command,
            session: None,
        };
        assert!(handle(
            &yinz_runtime::RuntimePaths::from_process().unwrap(),
            &serde_json::to_string(&request).unwrap(),
            &mut CliArgs::default()
        )
        .is_err());
    }
}

#[test]
fn remote_helper_rejects_unknown_commands_with_matching_contracts() {
    let request = serde_json::json!({
        "version": "other",
        "contract": CLIENT_SERVER_CONTRACT_VERSION,
        "bootstrap": REMOTE_BOOTSTRAP_VERSION,
        "command": {"CommandFromAnotherVersion": {}},
        "session": null,
    })
    .to_string();
    let error = handle(
        &yinz_runtime::RuntimePaths::from_process().unwrap(),
        &request,
        &mut CliArgs::default(),
    )
    .unwrap_err();
    assert!(
        format!("{error:#}").contains("decode remote CLI request"),
        "{error:#}"
    );
}

#[test]
fn remote_helper_keeps_this_hosts_configuration_location() {
    let parsed = CliArgs {
        config: Some("/host/config.kdl".into()),
        config_dir: Some("/host/config".into()),
        session: Some("ignored".into()),
        ..Default::default()
    };
    let opts = host_options(
        Command::Sessions(Sessions::ListSessions {
            no_formatting: false,
            short: false,
            exited: false,
            reverse: false,
        }),
        Some("work".into()),
        &parsed,
    );
    assert_eq!(opts.config, parsed.config);
    assert_eq!(opts.config_dir, parsed.config_dir);
    assert_eq!(opts.session.as_deref(), Some("work"));
}

#[test]
fn running_sessions_are_selected_implicitly_before_unreachable_ones() {
    use yinz_cli::{
        session_picker::{Destination, PickerRow},
        sessions::SessionListing,
    };
    let row = |name: &str, listing| PickerRow {
        label: name.into(),
        destination: Some(Destination::Remote {
            host: "host".into(),
            name: name.into(),
        }),
        status: None,
        age: Duration::ZERO,
        listing,
        current: false,
    };
    let names = selectable_names(vec![
        row("wedged", SessionListing::Unresponsive),
        row("work", SessionListing::Running),
        row("sandboxed", SessionListing::Denied),
    ]);
    assert_eq!(names, vec![SessionName::new("work")]);

    let select = |rows| select_name(None, selectable_names(rows), "host");
    // A session that missed its probe exists. Connecting waits for it or says what is wrong.
    for listing in [SessionListing::Unresponsive, SessionListing::Denied] {
        assert_eq!(
            select(vec![row("busy", listing)]).unwrap(),
            SessionName::new("busy")
        );
    }
    let error = select(vec![
        row("busy", SessionListing::Unresponsive),
        row("stalled", SessionListing::Unresponsive),
    ])
    .unwrap_err()
    .to_string();
    assert!(error.ends_with("active sessions: busy, stalled"), "{error}");
    assert_eq!(
        select(Vec::new()).unwrap_err().to_string(),
        "No active yinz sessions found on host"
    );
}

#[test]
fn connecting_retries_only_unresponsive_sessions_and_is_bounded() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use yinz_client::remote_failure::{BootstrapCategory, BootstrapError};
    let refusal = |category| -> anyhow::Error {
        BootstrapError {
            category,
            diagnostic: anyhow!("{category:?}"),
        }
        .into()
    };
    let within = Duration::from_secs(30);
    let running = AtomicBool::new(false);

    let mut attempts = 0;
    let connected = connect_when_ready(within, &running, || {
        attempts += 1;
        if attempts < 3 {
            return Err(refusal(BootstrapCategory::Unresponsive)).context("bootstrap");
        }
        Ok(attempts)
    });
    assert_eq!(connected.unwrap(), 3);

    for category in [BootstrapCategory::SessionMissing, BootstrapCategory::Other] {
        let mut attempts = 0;
        let refused = connect_when_ready::<()>(within, &running, || {
            attempts += 1;
            Err(refusal(category))
        });
        assert_eq!(refused.unwrap_err().to_string(), format!("{category:?}"));
        assert_eq!(attempts, 1);
    }

    // No time is left, or the user interrupted the command.
    for (within, interrupt) in [(Duration::ZERO, false), (within, true)] {
        let cancelled = AtomicBool::new(false);
        let mut attempts = 0;
        let refused = connect_when_ready::<()>(within, &cancelled, || {
            attempts += 1;
            cancelled.store(interrupt, Ordering::Release);
            Err(refusal(BootstrapCategory::Unresponsive))
        });
        assert_eq!(refused.unwrap_err().to_string(), "Unresponsive");
        assert_eq!(attempts, 1);
    }
}

#[test]
fn only_config_consuming_actions_read_the_remote_configuration() {
    std::thread::Builder::new()
        .stack_size(8 * 1024 * 1024)
        .spawn(|| {
            for (tail, expected) in [
                (vec!["action", "list-panes"], false),
                // Layouts are read here and name no host directory, so these need no read.
                (vec!["action", "new-tab"], false),
                (vec!["action", "switch-session", "other"], false),
                (
                    vec!["action", "reconfigure", "--kdl", "pane_frames false"],
                    true,
                ),
                (vec!["run", "--", "/usr/bin/true"], false),
            ] {
                let args: Vec<_> = ["yinz"].into_iter().chain(tail.iter().copied()).collect();
                let opts = parse(&args);
                assert_eq!(
                    reads_session_config(opts.command.as_ref()),
                    expected,
                    "{args:?}"
                );
            }
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn large_remote_configuration_preserves_custom_plugin_aliases() {
    let config = Config::from_kdl(
        &format!(
            "plugins {{ custom-remote location=\"yinz:tab-bar\" {{ greeting \"{}\"; }}; }}",
            "x".repeat(4 * 1024 * 1024)
        ),
        None,
    )
    .unwrap();
    let response = serde_json::to_vec(&config.to_string(false).unwrap()).unwrap();
    assert!(response.len() > 4 * 1024 * 1024);
    let dir = tempfile::tempdir().unwrap();
    let response_path = dir.path().join("response.json");
    std::fs::write(&response_path, response).unwrap();
    yinz_test_support::write_warm_script(
        &dir.path().join("ssh"),
        "exec /bin/cat \"$YINZ_TEST_CONFIG_RESPONSE\"",
    );
    let env = yinz_types::envs::EnvironmentVariables::from_data(
        [
            ("PATH".into(), dir.path().to_str().unwrap().into()),
            (
                "YINZ_TEST_CONFIG_RESPONSE".into(),
                response_path.to_str().unwrap().into(),
            ),
        ]
        .into(),
    );
    let request = Request {
        version: VERSION.into(),
        contract: CLIENT_SERVER_CONTRACT_VERSION,
        bootstrap: REMOTE_BOOTSTRAP_VERSION,
        command: None,
        session: None,
    };

    let valid = std::fs::read(&response_path).unwrap();
    let stale = serde_json::to_vec("plugins { custom-remote location=\"file:old.scm\"; }").unwrap();
    std::fs::write(&response_path, &stale).unwrap();
    let error = read_remote_config(
        "host",
        &request,
        &env,
        &std::sync::atomic::AtomicBool::new(false),
        None,
    )
    .unwrap_err();
    let error = format!("{error:#}");
    assert!(
        error.contains("old.scm") && error.contains("plugin.kdl"),
        "{error}"
    );
    assert_eq!(std::fs::read(&response_path).unwrap(), stale);
    std::fs::write(&response_path, valid).unwrap();
    let parsed = read_remote_config(
        "host",
        &request,
        &env,
        &std::sync::atomic::AtomicBool::new(false),
        None,
    )
    .unwrap();

    assert_eq!(
        parsed.plugins.aliases.get("custom-remote").unwrap(),
        config.plugins.aliases.get("custom-remote").unwrap()
    );
}

#[test]
fn only_a_rejected_helper_command_reports_a_version_mismatch() {
    let rejected = b"error: unrecognized subcommand 'remote-command'\n";
    assert!(version_rejection("host", 2, rejected)
        .unwrap()
        .to_string()
        .contains("Yinz compatibility mismatch"));
    assert!(version_rejection("host", 0, rejected).is_none());
    assert!(version_rejection("host", 1, b"plugin: unexpected argument 'x'\n").is_none());
    let compared = b"Error: check remote CLI request: Yinz compatibility mismatch: this machine has Yinz 9; peer has Yinz 1.\n";
    assert!(version_rejection("host", 1, compared)
        .unwrap()
        .to_string()
        .starts_with("host reported: "));
}

#[test]
fn host_commands_keep_their_exit_status_and_forward_stderr() {
    let cancellation = StartupCancellation::new().unwrap();
    let mut command = ProcessCommand::new("sh");
    command.args(["-c", "echo diagnostic >&2; exit 3"]);
    assert_eq!(run_host("host", command, &cancellation).unwrap(), 3);
    let mut command = ProcessCommand::new("sh");
    command.args([
        "-c",
        "echo \"error: unrecognized subcommand 'remote-command'\" >&2; exit 2",
    ]);
    assert!(format!(
        "{:#}",
        run_host("host", command, &cancellation).unwrap_err()
    )
    .contains("Yinz compatibility mismatch"));
}

#[test]
fn ssh_request_quotes_json_without_a_remote_terminal() {
    let request = Request {
        version: VERSION.into(),
        contract: CLIENT_SERVER_CONTRACT_VERSION,
        bootstrap: REMOTE_BOOTSTRAP_VERSION,
        command: Some(Command::Sessions(Sessions::KillSession {
            target_session: Some("a'$(touch bad)".into()),
        })),
        session: None,
    };
    let command = ssh_command("alias", &request, &Default::default()).unwrap();
    let args: Vec<_> = command
        .get_args()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    assert!(args.contains(&"-T".to_owned()));
    assert!(args.last().unwrap().contains("'\\''"));
    assert!(ssh_command("-oProxyCommand=bad", &request, &Default::default()).is_err());
}

#[test]
fn set_password_is_always_local() {
    for (password_stdin, clear, revoke_sessions) in [
        (false, false, false),
        (true, false, false),
        (false, true, false),
        (false, false, true),
    ] {
        assert_eq!(
            route(Some(&Command::SetPassword {
                password_stdin,
                clear,
                revoke_sessions
            })),
            Route::Local
        );
    }
}

#[test]
fn web_status_clears_inherited_remote_without_contact() {
    let mut opts = CliArgs {
        remote: Some("must-not-contact.invalid".into()),
        command: Some(Command::Web(yinz_cli::args::Web::Status {
            https_port: None,
        })),
        ..Default::default()
    };
    dispatch(
        &yinz_runtime::RuntimePaths::from_process().unwrap(),
        &mut opts,
    )
    .unwrap();
    assert!(opts.remote.is_none());
}

#[test]
fn closeout_requests_route_to_the_selected_session() {
    std::thread::Builder::new()
        .stack_size(8 * 1024 * 1024)
        .spawn(|| {
            for tail in [
                vec!["closeout-support"],
                vec!["closeout-snapshot", "terminal_7"],
                vec!["closeout-close", "--fence", "{}"],
            ] {
                let argv: Vec<_> = ["yinz", "--remote", "host", "--session", "original", "agent"]
                    .into_iter()
                    .chain(tail)
                    .collect();
                let opts = parse(&argv);
                assert_eq!(route(opts.command.as_ref()), Route::Session);
            }
        })
        .unwrap()
        .join()
        .unwrap();
}

/// Layouts the remote configuration's actions name are input files read on this machine, so
/// they resolve against the local discovered layout dir.
#[test]
fn remote_configuration_resolves_named_layouts_in_the_local_layout_dir() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("layouts")).unwrap();
    std::fs::write(dir.path().join("layouts/dev.kdl"), "layout { pane; }\n").unwrap();
    let kdl = r#"keybinds { normal { bind "Alt y" { NewTab { layout "dev"; }; }; }; }"#;
    let stdout = serde_json::to_vec(kdl).unwrap();
    let found = parse_remote_config(&stdout, Some(&dir.path().join("layouts"))).unwrap();
    assert_eq!(found.unresolved_layouts(), []);
    let missing = parse_remote_config(&stdout, None).unwrap();
    let [unresolved] = missing.unresolved_layouts().try_into().unwrap();
    assert_eq!(unresolved.layout, std::path::Path::new("dev"));
}

#[test]
fn terminal_dispatch_leaves_the_remote_for_the_native_launcher() {
    // Clap's complete command tree requires more stack than a default test thread.
    std::thread::Builder::new()
        .stack_size(8 * 1024 * 1024)
        .spawn(|| {
            let paths = yinz_runtime::RuntimePaths::from_process().unwrap();
            for args in [
                vec!["yinz", "terminal", "--remote", "box", "demo"],
                vec!["yinz", "--remote", "box", "terminal", "--create", "demo"],
            ] {
                let mut opts = parse(&args);
                dispatch(&paths, &mut opts).unwrap();
                assert_eq!(opts.remote.as_deref(), Some("box"), "{args:?}");
                assert!(selected().is_none(), "{args:?}");
            }
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn the_first_published_exit_signal_wins() {
    // EXIT_SIGNAL is process-wide; nextest runs each test in its own process.
    assert_eq!(exit_signal(), None);
    publish_exit_signal(143);
    publish_exit_signal(129);
    assert_eq!(exit_signal(), Some(143));
}

#[test]
fn a_host_request_restarts_without_the_callers_pane() {
    let args = ["yinz", "remote-command", "{}"].map(std::ffi::OsString::from);
    let command = without_caller_pane(Path::new("/image"), args.into_iter());
    assert_eq!(command.get_program(), "/image");
    assert!(command.get_args().eq(["remote-command", "{}"]));
    let removed: std::collections::BTreeMap<_, _> = command.get_envs().collect();
    assert_eq!(removed, CALLER_PANE.map(|key| (key.as_ref(), None)).into());

    // With a caller pane, the real program still answers, and only once.
    let request = Request {
        version: VERSION.into(),
        contract: CLIENT_SERVER_CONTRACT_VERSION,
        bootstrap: REMOTE_BOOTSTRAP_VERSION,
        command: Some(Command::Sessions(Sessions::ListSessions {
            no_formatting: true,
            short: false,
            exited: false,
            reverse: false,
        })),
        session: None,
    };
    let request = serde_json::to_string(&request).unwrap();
    let directory = tempfile::tempdir().unwrap();
    let answer = |caller: bool| {
        let binary = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/debug/yinz");
        let mut command = ProcessCommand::new(binary);
        command.args(["remote-command", &request]);
        for key in [
            "HOME",
            "XDG_DATA_HOME",
            "XDG_CACHE_HOME",
            "XDG_CONFIG_HOME",
            "TMPDIR",
            "YINZ_SOCKET_DIR",
        ] {
            command.env(key, directory.path());
        }
        for key in CALLER_PANE {
            if caller {
                command.env(key, "stale");
            } else {
                command.env_remove(key);
            }
        }
        command.output().unwrap()
    };
    let (expected, output) = (answer(false), answer(true));
    assert!(!expected.stdout.is_empty() || !expected.stderr.is_empty());
    assert_eq!(output, expected);
}
