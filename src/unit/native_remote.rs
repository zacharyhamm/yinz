use super::*;
use std::time::Duration;
use yinz_types::input::native_terminal::RemoteTransport;

/// Clap's complete command tree requires more stack than a default test thread.
fn with_stack(test: impl FnOnce() + Send + 'static) {
    std::thread::Builder::new()
        .stack_size(8 * 1024 * 1024)
        .spawn(test)
        .unwrap()
        .join()
        .unwrap();
}

fn terminal(args: &[&str]) -> (TerminalArgs, CliArgs) {
    let opts = CliArgs::try_parse_invocation(args.iter().copied()).unwrap();
    let Some(yinz_cli::args::Command::Terminal(terminal)) = opts.command.clone() else {
        panic!("{args:?} did not parse as terminal");
    };
    (terminal, opts)
}

#[test]
fn local_overrides_are_refused_before_any_ssh() {
    with_stack(|| {
        for args in [
            vec![
                "yinz",
                "terminal",
                "--remote",
                "box",
                "demo",
                "options",
                "--pane-frames",
                "false",
            ],
            vec![
                "yinz",
                "terminal",
                "--remote",
                "box",
                "demo",
                "--working-directory",
                "/tmp",
            ],
            vec![
                "yinz",
                "--data-dir",
                "/tmp/data",
                "terminal",
                "--remote",
                "box",
                "demo",
            ],
            vec![
                "yinz", "--layout", "compact", "terminal", "--remote", "box", "demo",
            ],
            vec![
                "yinz",
                "--session",
                "other",
                "terminal",
                "--remote",
                "box",
                "demo",
            ],
            vec![
                "yinz",
                "--max-panes",
                "3",
                "terminal",
                "--remote",
                "box",
                "demo",
            ],
        ] {
            let (terminal, opts) = terminal(&args);
            let error = validate(&terminal, &opts, "box").unwrap_err();
            assert_eq!(error.to_string(), LOCAL_OVERRIDES, "{args:?}");
        }
    });
}

#[test]
fn create_needs_a_session_and_names_and_hosts_are_validated() {
    with_stack(|| {
        let (args, opts) = terminal(&["yinz", "terminal", "--remote", "box", "--create"]);
        assert_eq!(
            validate(&args, &opts, "box").unwrap_err().to_string(),
            "yinz terminal --remote with --create requires a session name"
        );
        let (args, opts) = terminal(&["yinz", "terminal", "--remote", "box", "bad/name"]);
        assert!(validate(&args, &opts, "box").is_err());
        let (args, opts) = terminal(&["yinz", "terminal", "--remote=-oProxyCommand=x", "demo"]);
        assert!(validate(&args, &opts, "-oProxyCommand=x").is_err());
        for argv in [
            &["yinz", "--remote", "box", "terminal", "--create", "options"][..],
            &["yinz", "terminal", "options", "--remote", "box"],
        ] {
            let (args, opts) = terminal(argv);
            assert_eq!(args.session_name.as_deref(), Some("options"));
            assert_eq!(opts.remote.as_deref(), Some("box"));
            validate(&args, &opts, "box").unwrap();
        }
        for args in [
            vec!["yinz", "terminal", "--remote", "box", "demo"],
            vec![
                "yinz", "terminal", "--remote", "user@box", "demo", "--create",
            ],
            vec!["yinz", "--remote", "box", "terminal"],
        ] {
            let (terminal, opts) = terminal(&args);
            let host = opts.remote.clone().unwrap();
            validate(&terminal, &opts, &host).unwrap();
        }
    });
}

#[test]
fn named_sessions_map_to_attach_or_create_without_discovery() {
    let cancelled = AtomicBool::new(false);
    let env = Default::default();
    // An expired discovery deadline proves no SSH runs for a named session.
    let past = Instant::now();
    assert_eq!(
        target("box", Some("demo"), false, &cancelled, past, &env).unwrap(),
        RemoteTarget::Attach("demo".into())
    );
    assert_eq!(
        target("box", Some("demo"), true, &cancelled, past, &env).unwrap(),
        RemoteTarget::Create("demo".into())
    );
    let error = target("box", None, false, &cancelled, past, &env).unwrap_err();
    assert!(
        format!("{error:#}").contains("Remote attachment deadline expired"),
        "{error:#}"
    );
}

#[test]
fn discovery_and_bootstrap_share_one_budget_within_a_bounded_run() {
    let now = Instant::now();
    let (discovery, bootstrap) = connect_deadlines(now, None);
    assert_eq!(bootstrap, now + remote_sessions::CONNECT_BUDGET);
    assert_eq!(discovery, now + remote_sessions::DISCOVERY_BUDGET);
    assert!(discovery <= bootstrap);
    let (discovery, bootstrap) = connect_deadlines(now, Some(now + Duration::from_secs(5)));
    assert_eq!(bootstrap, now + Duration::from_secs(5));
    assert_eq!(discovery, bootstrap);
    let (_, bootstrap) = connect_deadlines(now, Some(now + Duration::from_secs(600)));
    assert_eq!(bootstrap, now + remote_sessions::CONNECT_BUDGET);
}

#[test]
fn discovery_messages_name_the_native_command() {
    let row = |name: &str| yinz_cli::session_picker::PickerRow {
        label: format!("box / {name}"),
        destination: Some(yinz_cli::session_picker::Destination::Remote {
            host: "box".into(),
            name: name.into(),
        }),
        age: Duration::ZERO,
        listing: yinz_cli::sessions::SessionListing::Running,
        current: false,
        status: None,
    };
    assert_eq!(
        choose_session("box", &[row("one"), row("two")]).to_string(),
        "Choose a session on box with `yinz terminal --remote box SESSION`. Sessions on box: one, two"
    );
}

#[test]
fn only_host_key_failures_gain_the_hint() {
    let failed =
        anyhow!("Host key verification failed.").context("run remote session bootstrap on box");
    let hinted = format!("{:#}", with_host_key_hint(failed, "box"));
    assert_eq!(
        hinted,
        "run remote session bootstrap on box: Host key verification failed.\nVerify box's host key by connecting once with `ssh box` in a terminal, then retry."
    );
    let changed = anyhow!("@@@ WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED! @@@");
    assert!(format!("{:#}", with_host_key_hint(changed, "box")).ends_with("then retry."));
    let denied = anyhow!("Permission denied (publickey).").context("SSH bootstrap on box failed");
    assert_eq!(
        format!("{:#}", with_host_key_hint(denied, "box")),
        "SSH bootstrap on box failed: Permission denied (publickey)."
    );
}

/// A recovery reattaches to the session's existing name, whether or not the run started with
/// `--create`: the launch target creates, the reattach target never does.
#[test]
fn reattach_always_attaches_even_after_create() {
    let cancelled = AtomicBool::new(false);
    let env = Default::default();
    let past = Instant::now();
    for create in [false, true] {
        let launch = target("box", Some("demo"), create, &cancelled, past, &env).unwrap();
        assert_eq!(launch == RemoteTarget::Create("demo".into()), create);
        assert_eq!(reattach_target("demo"), RemoteTarget::Attach("demo".into()));
    }
}

/// Each attempt reuses the environment and transport the launch read, targets the name it is given (the
/// window's current one, renames included), and never reads the configuration itself.
#[test]
fn reattach_reuses_the_launch_environment_and_attaches_by_name() {
    use std::sync::Mutex;
    let seen = Arc::new(Mutex::new(Vec::new()));
    let settings = Arc::new(OnceLock::new());
    let reattach = {
        let seen = seen.clone();
        reattach_with(
            "box".into(),
            settings.clone(),
            Arc::new(move |host, target, settings, _, _| {
                seen.lock()
                    .unwrap()
                    .push((host.to_owned(), target, settings.clone()));
                Err(anyhow!("Host key verification failed."))
            }),
        )
    };
    let cancelled = AtomicBool::new(false);
    let deadline = Instant::now() + Duration::from_secs(30);
    // Before the launch read anything, an attempt fails permanently rather than retrying.
    let error = reattach("demo", &cancelled, deadline).unwrap_err();
    let failure = yinz_client::remote_failure::ConnectionFailure::classify(error, &cancelled);
    assert_eq!(
        failure.kind,
        yinz_client::remote_failure::FailureKind::Permanent
    );
    assert!(seen.lock().unwrap().is_empty());
    let captured = RemoteSettings {
        env: yinz_types::envs::EnvironmentVariables::from_data(
            [("PATH".into(), "/captured/bin".into())].into(),
        ),
        transport: RemoteTransport::Quic,
        quic_keep_alive_ms: "1555".parse().unwrap(),
    };
    assert!(settings.set(captured.clone()).is_ok());
    for name in ["demo", "renamed"] {
        let error = reattach(name, &cancelled, deadline).unwrap_err();
        // Errors keep the launch's host-key hint.
        assert!(format!("{error:#}").ends_with("then retry."), "{error:#}");
    }
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 2);
    for ((host, target, settings), name) in seen.iter().zip(["demo", "renamed"]) {
        assert_eq!(host, "box");
        assert_eq!(target, &RemoteTarget::Attach(name.into()));
        assert_eq!(settings, &captured, "the attempt used other settings");
    }
}

/// The transport and the SSH environment come together from the files `--config` and
/// `--config-dir` select on this machine, drop-ins included. Reading them runs no SSH, so the
/// remote host cannot supply either.
#[test]
fn remote_transport_is_read_from_the_windows_own_configuration() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let paths = yinz_runtime::RuntimePaths::resolve(&yinz_runtime::paths::PathInputs::for_root(
        &root.join("runtime"),
    ))
    .unwrap();
    let config = root.join("config.kdl");
    let opts = CliArgs {
        config: Some(config.clone()),
        config_dir: Some(root.clone()),
        ..Default::default()
    };
    let read = |text: &str| {
        std::fs::write(&config, text).unwrap();
        read_settings(&paths, &opts)
    };
    let env = yinz_types::envs::EnvironmentVariables::from_data(
        [("PATH".into(), "/window/bin".into())].into(),
    );
    let base = "env { PATH \"/window/bin\"; }\n";
    for (setting, transport) in [
        ("", RemoteTransport::Ssh),
        (
            "terminal { remote_transport \"ssh\"; }",
            RemoteTransport::Ssh,
        ),
        (
            "terminal { remote_transport \"quic\"; }",
            RemoteTransport::Quic,
        ),
    ] {
        assert_eq!(
            read(&format!("{base}{setting}")).unwrap(),
            RemoteSettings {
                env: env.clone(),
                transport,
                quic_keep_alive_ms: Default::default(),
            },
            "{setting:?}"
        );
    }
    let custom = read("terminal { remote_transport \"quic\"; quic_keep_alive_ms 1555; }").unwrap();
    assert_eq!(custom.quic_keep_alive_ms.millis(), 1555);
    let error = read("terminal { quic_keep_alive_ms 499; }").unwrap_err();
    assert!(format!("{error:#}").contains("500 to 30000"), "{error:#}");
    // A remote launch must point back to the setting in the local file.
    let error = read(&format!("{base}terminal {{ remote_transport \"tcp\"; }}")).unwrap_err();
    let message = format!("{error:#}");
    assert!(
        message.contains(&format!("{}:2:", config.display())),
        "{message}"
    );
    assert!(
        message.contains("terminal remote_transport must be \"ssh\" or \"quic\""),
        "{message}"
    );
    // A drop-in overrides the main file, back to an explicit ssh too.
    let overlay = root.join("config.d");
    std::fs::create_dir_all(&overlay).unwrap();
    for (main, drop_in, transport) in [
        ("ssh", "quic", RemoteTransport::Quic),
        ("quic", "ssh", RemoteTransport::Ssh),
    ] {
        std::fs::write(
            overlay.join("10-transport.kdl"),
            format!("terminal {{ remote_transport \"{drop_in}\"; }}"),
        )
        .unwrap();
        let settings = read(&format!(
            "{base}terminal {{ remote_transport \"{main}\"; }}"
        ))
        .unwrap();
        assert_eq!(settings.transport, transport, "{main} then {drop_in}");
        assert_eq!(settings.env, env);
    }
}

/// Launch, recovery, an update's successor and the picker all act on the transport the window
/// captured: only `quic` looks for a helper and starts a tunnel. The stub `ssh` answers the
/// bootstrap alone, so both transports end in a refused `-L`.
#[test]
fn every_native_route_connects_with_the_captured_transport() {
    use yinz_runtime::consts::{CLIENT_SERVER_CONTRACT_VERSION, REMOTE_BOOTSTRAP_VERSION, VERSION};
    type Route = fn(&yinz_runtime::RuntimePaths, &CliArgs, RemoteSettings) -> Result<()>;
    fn helper() -> std::io::Result<PathBuf> {
        Ok("/usr/bin/true".into())
    }
    fn no_helper() -> std::io::Result<PathBuf> {
        Err(std::io::Error::other("no image"))
    }
    fn launch(
        paths: &yinz_runtime::RuntimePaths,
        opts: &CliArgs,
        helper: TunnelHelper,
    ) -> Result<()> {
        let cancelled = AtomicBool::new(false);
        prepare(
            paths,
            opts,
            "box",
            Some("demo"),
            false,
            helper,
            &cancelled,
            None,
        )
        .map(drop)
    }
    let routes: [(&str, Route); 4] = [
        ("launch", |paths, opts, _| launch(paths, opts, helper)),
        ("recovery", |paths, _, settings| {
            let settings = Arc::new(OnceLock::from(settings));
            let reattach = reattach(paths, "box".into(), settings, helper);
            reattach("demo", &AtomicBool::new(false), deadline()).map(drop)
        }),
        ("successor", |paths, _, settings| {
            let reattach = (remote_hooks().reattach)(paths, "box".into(), settings);
            reattach("demo", &AtomicBool::new(false), deadline()).map(drop)
        }),
        ("picker", |paths, _, settings| {
            let target = RemoteTarget::Attach("demo".into());
            let cancelled = AtomicBool::new(false);
            (remote_hooks().prepare)(paths, "box", target, &settings, deadline(), &cancelled)
                .map(drop)
        }),
    ];
    fn deadline() -> Instant {
        Instant::now() + yinz_test_support::default_timeout()
    }

    // The canonical macOS TMPDIR can leave too little room for the client socket name.
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let root = dir.path().canonicalize().unwrap();
    let paths = yinz_runtime::RuntimePaths::resolve(&yinz_runtime::paths::PathInputs::for_root(
        &root.join("r"),
    ))
    .unwrap();
    let endpoint = serde_json::to_string(&remote_sessions::Endpoint {
        session_name: "demo".into(),
        socket: "/remote/demo".into(),
        yinz_version: VERSION.into(),
        build_version: None,
        contract_version: CLIENT_SERVER_CONTRACT_VERSION,
        bootstrap_version: REMOTE_BOOTSTRAP_VERSION,
        supports_quic_keep_alive: true,
    })
    .unwrap();
    yinz_test_support::write_warm_script(
        &root.join("ssh"),
        &format!(
            r#"
case " $* " in
  *" -G "*) kind=G ;;
  *" -L "*) kind=L ;;
  *"'remote-session'"*) kind=B; echo '{endpoint}' ;;
  *) kind=other ;;
esac
echo $kind >> '{}/calls'
[ $kind = B ]"#,
            root.display()
        ),
    );
    let calls = || {
        let calls = std::fs::read_to_string(root.join("calls")).unwrap_or_default();
        let _ = std::fs::remove_file(root.join("calls"));
        calls.lines().collect::<String>()
    };
    let config = root.join("config.kdl");
    let opts = CliArgs {
        config: Some(config.clone()),
        config_dir: Some(root.clone()),
        ..Default::default()
    };
    for (transport, expected) in [("ssh", "BL"), ("quic", "BGL")] {
        std::fs::write(
            &config,
            format!(
                "env {{ PATH \"{}\"; }}\nterminal {{ remote_transport \"{transport}\"; }}",
                root.display()
            ),
        )
        .unwrap();
        let settings = read_settings(&paths, &opts).unwrap();
        for (name, route) in &routes {
            let error = route(&paths, &opts, settings.clone()).unwrap_err();
            assert_eq!(calls(), expected, "{name} over {transport}: {error:#}");
        }
        // Without its helper a tunnel cannot start, which is a fault of this machine.
        let error = format!("{:#}", launch(&paths, &opts, no_helper).unwrap_err());
        let quic = transport == "quic";
        assert_eq!(error.contains("find this Yinz"), quic, "{error}");
        assert_eq!(calls().is_empty(), quic);
    }
}

/// The windows' hook asks the host for the session as it is. A host that does not have it answers
/// with an error, and is never asked to create it.
#[test]
fn remote_hooks_attach_without_creating() {
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let root = dir.path().canonicalize().unwrap();
    let paths = yinz_runtime::RuntimePaths::resolve(&yinz_runtime::paths::PathInputs::for_root(
        &root.join("r"),
    ))
    .unwrap();
    yinz_test_support::write_warm_script(
        &root.join("ssh"),
        &format!(
            "echo \"$*\" >> '{}/calls'\necho 'Error: Session \"demo\" was not found' >&2\nexit 1",
            root.display()
        ),
    );
    let settings = RemoteSettings {
        env: yinz_types::envs::EnvironmentVariables::from_data(
            [("PATH".into(), root.to_str().unwrap().into())].into(),
        ),
        ..Default::default()
    };
    let reattach = (remote_hooks().reattach)(&paths, "box".into(), settings);
    let deadline = Instant::now() + yinz_test_support::default_timeout();
    let error = reattach("demo", &AtomicBool::new(false), deadline).unwrap_err();
    assert!(
        format!("{error:#}").contains("Session \"demo\" was not found"),
        "{error:#}"
    );
    let calls = std::fs::read_to_string(root.join("calls")).unwrap();
    assert_eq!(calls.lines().count(), 1, "{calls}");
    assert!(
        calls.contains("'remote-session'") && calls.trim_end().ends_with("'--' 'demo'"),
        "{calls}"
    );
    assert!(
        !calls.contains("--create") && !calls.contains("--new"),
        "{calls}"
    );
}

/// The replacement completes bootstrap and loses the probe reply through its new forward.
#[test]
fn interrupted_probe_classifies_ssh_diagnostics_without_the_session_label() {
    use yinz_client::remote_failure::{ConnectionFailure, FailureKind};
    use yinz_runtime::consts::{CLIENT_SERVER_CONTRACT_VERSION, REMOTE_BOOTSTRAP_VERSION, VERSION};

    let name = "host key verification failed";
    // The canonical macOS TMPDIR can leave too little room for the client socket name.
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let root = dir.path().canonicalize().unwrap();
    let endpoint = remote_sessions::Endpoint {
        session_name: name.into(),
        socket: format!("/remote/{name}").into(),
        yinz_version: VERSION.into(),
        build_version: None,
        contract_version: CLIENT_SERVER_CONTRACT_VERSION,
        bootstrap_version: REMOTE_BOOTSTRAP_VERSION,
        supports_quic_keep_alive: true,
    };
    std::fs::write(
        root.join("endpoint"),
        serde_json::to_vec(&endpoint).unwrap(),
    )
    .unwrap();
    // Accept the forward readiness check, then read the probe and close without answering.
    std::fs::write(
        root.join("forward.py"),
        r#"
import pathlib, socket, sys
directory = pathlib.Path(__file__).parent
local, remote = sys.argv[1].split(":", 1)
stderr = (directory / "stderr").read_text().replace("{remote}", remote)
print(stderr, file=sys.stderr, flush=True)
listener = socket.socket(socket.AF_UNIX)
listener.bind(local)
listener.listen()
listener.accept()[0].close()
with listener.accept()[0] as probe:
    probe.recv(4096)
"#,
    )
    .unwrap();
    yinz_test_support::write_warm_script(
        &root.join("ssh"),
        r#"
while [ "$#" -gt 0 ]; do
    if [ "$1" = "-L" ]; then exec /usr/bin/python3 "$STUB/forward.py" "$2"; fi
    shift
done
exec /bin/cat "$STUB/endpoint"
"#,
    );
    let sockets = root.join("sessions");
    let env = yinz_types::envs::EnvironmentVariables::from_data(
        [
            ("PATH".into(), root.to_str().unwrap().into()),
            ("STUB".into(), root.to_str().unwrap().into()),
        ]
        .into(),
    );
    let reattach = reattach_with(
        "box".into(),
        Arc::new(OnceLock::from(RemoteSettings {
            env,
            ..Default::default()
        })),
        Arc::new(move |host, target, settings, deadline, cancelled| {
            remote_sessions::prepare_remote(
                &sockets,
                host,
                target,
                None,
                &settings.env,
                deadline,
                cancelled,
            )
        }),
    );
    let cancelled = AtomicBool::new(false);
    for (stderr, kind, hint) in [
        ("", FailureKind::Retryable, false),
        (
            "debug1: Local connections to /local/socket:-2 forwarded to remote address {remote}:-2\n\
             debug1: Connection to port -2 forwarding to {remote} port -2 requested.\n\
             channel 2: open failed: connect failed: open failed",
            FailureKind::Retryable,
            false,
        ),
        (
            "open failed: administratively prohibited",
            FailureKind::Permanent,
            false,
        ),
        (
            "Host key verification failed.",
            FailureKind::Permanent,
            true,
        ),
        (
            "debug1: Local connections to /local/socket:-2 forwarded to remote address {remote}:-2\n\
             Host key verification failed.",
            FailureKind::Permanent,
            true,
        ),
        (
            "No ED25519 host key is known for box and you have requested strict checking.\n\
             sshconnect2.c:verify_host_key_callback():104 (bin=/usr/bin/ssh, pid=3395006): Host key verification failed.",
            FailureKind::Permanent,
            true,
        ),
    ] {
        std::fs::write(root.join("stderr"), stderr).unwrap();
        let error = reattach(
            name,
            &cancelled,
            Instant::now() + yinz_test_support::default_timeout(),
        )
        .unwrap_err();
        let failure = ConnectionFailure::classify(error, &cancelled);
        let expected_stderr = stderr.replace("{remote}", endpoint.socket.to_str().unwrap());
        assert!(failure.diagnostic.contains(&expected_stderr), "{}", failure.diagnostic);
        assert_eq!(failure.kind, kind, "{}", failure.diagnostic);
        assert!(
            failure.diagnostic.contains(&format!(
                "remote session {name:?} on box is unreachable through SSH"
            )),
            "{}",
            failure.diagnostic
        );
        assert_eq!(
            failure.diagnostic.contains("Verify box's host key"),
            hint,
            "{}",
            failure.diagnostic
        );
    }
}

#[test]
fn native_inventory_cli_signal_route_uses_the_graphical_launcher_only_for_windows() {
    use crate::native_remote::{route, Launch};
    for headless in [true, false] {
        let args = TerminalArgs {
            headless,
            ..Default::default()
        };
        assert_eq!(
            route(&args, &Default::default()),
            if headless {
                Launch::LocalHeadless
            } else {
                Launch::Picker
            }
        );
        let opts = CliArgs {
            remote: Some("managed".into()),
            ..Default::default()
        };
        assert_eq!(
            route(&args, &opts),
            if headless {
                Launch::Managed("managed")
            } else {
                Launch::Picker
            }
        );
    }
    for args in [
        TerminalArgs {
            session_name: Some("work".into()),
            ..Default::default()
        },
        TerminalArgs {
            duration_secs: Some(5),
            ..Default::default()
        },
        TerminalArgs {
            index: Some(0),
            ..Default::default()
        },
    ] {
        assert_eq!(route(&args, &Default::default()), Launch::LocalWindow);
        let opts = CliArgs {
            remote: Some("managed".into()),
            ..Default::default()
        };
        assert_eq!(route(&args, &opts), Launch::Managed("managed"));
    }
}

#[test]
fn force_local_overrides_are_refused_before_any_ssh() {
    with_stack(|| {
        for argv in [
            [
                "yinz",
                "--remote",
                "box",
                "terminal",
                "demo",
                "--force-run-commands",
            ],
            [
                "yinz",
                "terminal",
                "--force-run-commands",
                "--remote",
                "box",
                "demo",
            ],
        ] {
            let (args, opts) = terminal(&argv);
            assert!(validate(&args, &opts, "box")
                .unwrap_err()
                .to_string()
                .contains("explicitly named local checkpoint"));
        }
    });
}
