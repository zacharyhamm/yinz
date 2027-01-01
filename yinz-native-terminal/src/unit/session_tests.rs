use super::*;
use yinz_types::data::SessionConnection;
use yinz_types::internal_ids::SessionName;

fn sessions(names: &[&str]) -> Vec<(SessionName, Duration)> {
    names
        .iter()
        .map(|name| ((*name).into(), Duration::ZERO))
        .collect()
}

fn parse_native(argv: &[&std::ffi::OsStr]) -> CliArgs {
    let argv: Vec<_> = argv.iter().map(|arg| arg.to_os_string()).collect();
    std::thread::Builder::new()
        .stack_size(32 * 1024 * 1024)
        .spawn(move || CliArgs::try_parse_invocation(argv).unwrap())
        .unwrap()
        .join()
        .unwrap()
}

#[test]
fn native_session_options_literal_route() {
    let opts = parse_native(&["yinz", "terminal", "--create", "options"].map(std::ffi::OsStr::new));
    let Some(yinz_cli::args::Command::Terminal(args)) = &opts.command else {
        panic!("expected terminal")
    };
    assert!(args.create);
    assert_eq!(
        select_session_name(args, &opts, &sessions(&["unrelated"]), None).unwrap(),
        "options"
    );
}

#[cfg(unix)]
#[test]
fn native_session_options_reject_invalid_shell_before_startup() {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
    let opts = parse_native(&[
        OsStr::new("yinz"),
        OsStr::new("terminal"),
        OsStr::new("--headless"),
        OsStr::new("demo"),
        OsStr::new("options"),
        OsStr::new("--default-shell"),
        OsStr::from_bytes(b"/bin/\xff"),
    ]);
    let Some(yinz_cli::args::Command::Terminal(args)) = opts.command.clone() else {
        panic!("expected terminal")
    };
    let error = crate::run(crate::testing::paths(), args, opts)
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("--default-shell") && error.contains("UTF-8"),
        "{error}"
    );
}

#[test]
fn recording_fifo_requires_a_ready_reader() {
    use std::io::Read;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("capture.fifo");
    nix::unistd::mkfifo(&path, nix::sys::stat::Mode::S_IRWXU).unwrap();
    Recorder::check_destination(&path).unwrap();
    let mut recorder = Recorder::new(Some(&path));
    let error = recorder.frame(b"first").unwrap_err().to_string();
    assert!(error.contains("start the named pipe reader"), "{error}");
    assert!(error.contains(path.to_str().unwrap()), "{error}");

    let ready_reader = File::options()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(&path)
        .unwrap();
    recorder.frame(b"first").unwrap();
    let mut reader = File::open(&path).unwrap();
    drop(ready_reader);
    let large_frame = vec![42; 4 * 1024 * 1024];
    std::thread::scope(|scope| {
        let drained = scope.spawn(|| {
            let mut captured = Vec::new();
            reader.read_to_end(&mut captured).unwrap();
            captured
        });
        let result = recorder.frame(&large_frame);
        drop(recorder);
        result.unwrap();
        let captured = drained.join().unwrap();
        assert_eq!(&captured[..9], b"\x05\x00\x00\x00first");
        assert_eq!(&captured[9..13], &(large_frame.len() as u32).to_le_bytes());
        assert_eq!(&captured[13..], large_frame);
    });
}

#[test]
fn graphical_capture_preflight_follows_the_recording_link_without_creating_its_target() {
    let dir = tempfile::tempdir().unwrap();
    let link = dir.path().join("capture.frames");
    std::os::unix::fs::symlink("output/new.frames", &link).unwrap();
    assert!(Recorder::check_destination(&link).is_err());
    let output = dir.path().join("output");
    std::fs::create_dir(&output).unwrap();
    Recorder::check_destination(&link).unwrap();
    assert!(!output.join("new.frames").try_exists().unwrap());
}

#[test]
fn render_negotiation_fallback_passes_literal_shell_arguments() {
    let name = "-team's demo $HOME";
    for (endpoint, expected) in [
        (Endpoint::Local, vec!["attach", "--", name]),
        (
            Endpoint::Forwarded(Some("Team's Mac".into())),
            vec!["attach", "--remote=Team's Mac", "--", name],
        ),
        (
            Endpoint::Forwarded(None),
            vec!["attach", "--remote", "HOST", "--", name],
        ),
    ] {
        let guidance = endpoint.ansi_attach(name);
        let command = guidance.split('`').nth(1).unwrap();
        // Capture argv from the literal command displayed to the user.
        let output = std::process::Command::new("/bin/sh")
            .arg("-c")
            .arg(format!("yinz() {{ printf '%s\\n' \"$@\"; }}\n{command}"))
            .output()
            .unwrap();
        assert!(output.status.success());
        assert_eq!(
            String::from_utf8(output.stdout)
                .unwrap()
                .lines()
                .collect::<Vec<_>>(),
            expected
        );
    }
}

#[test]
fn connection_lost_native_attach_passes_literal_shell_arguments() {
    for (host, name, expected) in [
        ("box", "-dev", "yinz terminal --remote box -- -dev"),
        (
            "Team's Mac",
            "-team's demo $HOME",
            "yinz terminal --remote 'Team'\\''s Mac' -- '-team'\\''s demo $HOME'",
        ),
    ] {
        let command = Endpoint::Forwarded(Some(host.into()))
            .native_attach(name, &CliArgs::default())
            .unwrap();
        assert_eq!(command, expected);
        // Capture argv from the literal command displayed to the user.
        let output = std::process::Command::new("/bin/sh")
            .arg("-c")
            .arg(format!("yinz() {{ printf '%s\\n' \"$@\"; }}\n{command}"))
            .output()
            .unwrap();
        assert!(output.status.success());
        assert_eq!(
            String::from_utf8(output.stdout)
                .unwrap()
                .lines()
                .collect::<Vec<_>>(),
            vec!["terminal", "--remote", host, "--", name]
        );
    }
    assert_eq!(
        Endpoint::Local.native_attach("work", &CliArgs::default()),
        None
    );
    assert_eq!(
        Endpoint::Forwarded(None).native_attach("work", &CliArgs::default()),
        None
    );
}

#[test]
fn native_relaunch_preserves_literal_config_selectors() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let file = Path::new("team's $config.kdl");
    let dir = Path::new(OsStr::from_bytes(b"/settings/\xff group"));
    for (file, dir) in [
        (Some(file), None),
        (None, Some(dir)),
        (Some(file), Some(dir)),
    ] {
        let opts = CliArgs {
            config: file.map(Path::to_owned),
            config_dir: dir.map(Path::to_owned),
            ..Default::default()
        };
        let command = native_remote_attach("build", "-night's work", &opts);
        let output = std::process::Command::new("/bin/sh")
            .arg("-c")
            .arg(format!(
                r#"yinz() {{ printf '%s\0' "$@"; }}
{command}"#
            ))
            .output()
            .unwrap();
        assert!(output.status.success());
        let mut expected = Vec::new();
        for (flag, path) in [("--config=", file), ("--config-dir=", dir)] {
            if let Some(path) = path {
                expected.extend_from_slice(flag.as_bytes());
                expected
                    .extend_from_slice(std::path::absolute(path).unwrap().as_os_str().as_bytes());
                expected.push(0);
            }
        }
        expected.extend_from_slice(b"terminal\0--remote\0build\0--\0-night's work\0");
        assert_eq!(output.stdout, expected);
    }
}

#[test]
fn connection_lost_marks_only_io_send_failures() {
    let refused = mark_send_failure(anyhow!(
        "refusing to send a 70000000 byte IPC frame, over the 67108864 byte limit"
    ));
    assert!(refused.downcast_ref::<SendFailed>().is_none());
    let broken = mark_send_failure(
        std::io::Error::new(std::io::ErrorKind::BrokenPipe, "IPC sender is closed").into(),
    );
    assert!(broken.downcast_ref::<SendFailed>().is_some());
    // Both display as the send context they replace, with the cause below it.
    for (error, cause) in [
        (
            &refused,
            "refusing to send a 70000000 byte IPC frame, over the 67108864 byte limit",
        ),
        (&broken, "IPC sender is closed"),
    ] {
        assert_eq!(error.to_string(), "send native client message");
        assert_eq!(
            format!("{error:#}"),
            format!("send native client message: {cause}")
        );
    }
}

#[test]
fn unnamed_reconnect_creates_a_fresh_name_regardless_of_sessions_or_startup_args() {
    for names in [vec![], vec!["existing-a"], vec!["existing-a", "existing-b"]] {
        for terminal_name in [None, Some("stale-terminal")] {
            for cli_name in [None, Some("stale-cli")] {
                let args = TerminalArgs {
                    session_name: terminal_name.map(str::to_owned),
                    index: Some(usize::MAX),
                    ..Default::default()
                };
                let opts = CliArgs {
                    session: cli_name.map(str::to_owned),
                    ..Default::default()
                };
                let name = select_session_name(
                    &args,
                    &opts,
                    &sessions(&names),
                    Some(&SessionConnection::default()),
                )
                .unwrap();
                assert!(!name.is_empty());
                assert!(!names.contains(&name.as_str()));
                assert_ne!(Some(name.as_str()), terminal_name);
                assert_ne!(Some(name.as_str()), cli_name);
                yinz_session::sessions::validate_session_name(&name).unwrap();
            }
        }
    }
}

#[test]
fn named_reconnect_uses_its_target_instead_of_startup_args() {
    let args = TerminalArgs {
        session_name: Some("stale-terminal".into()),
        index: Some(usize::MAX),
        ..Default::default()
    };
    let opts = CliArgs {
        session: Some("stale-cli".into()),
        ..Default::default()
    };
    for names in [
        vec![],
        vec!["destination"],
        vec!["existing-a", "existing-b"],
    ] {
        let target = SessionConnection {
            name: Some("destination".into()),
            ..Default::default()
        };
        assert_eq!(
            select_session_name(&args, &opts, &sessions(&names), Some(&target)).unwrap(),
            "destination"
        );
    }
}

#[test]
fn terminal_index_selects_first_and_last_and_reports_the_responding_count() {
    let opts = CliArgs::default();
    let ranked = sessions(&["beta", "alpha"]);
    for (index, expected) in [(0, "beta"), (1, "alpha")] {
        let args = TerminalArgs {
            index: Some(index),
            ..Default::default()
        };
        assert_eq!(
            select_session_name(&args, &opts, &ranked, None).unwrap(),
            expected
        );
    }
    for (index, ranked) in [(2, ranked.as_slice()), (0, &[][..])] {
        let args = TerminalArgs {
            index: Some(index),
            ..Default::default()
        };
        let error = select_session_name(&args, &opts, ranked, None)
            .unwrap_err()
            .to_string();
        assert!(error.contains(&format!("index {index}")), "{error}");
        assert!(
            error.contains(&format!("Responding sessions: {}", ranked.len())),
            "{error}"
        );
        assert!(error.contains("yinz list-sessions"), "{error}");
    }
}

#[test]
fn terminal_index_prepares_an_existing_attachment_in_both_modes() {
    let root = tempfile::tempdir().unwrap();
    let paths =
        yinz_runtime::RuntimePaths::resolve(&yinz_runtime::PathInputs::for_root(root.path()))
            .unwrap();
    for headless in [false, true] {
        let args = TerminalArgs {
            index: Some(1),
            headless,
            working_directory: Some(root.path().join("removed-project")),
            ..Default::default()
        };
        let prepared = prepare_connection(
            &paths,
            &args,
            &CliArgs::default(),
            SIZE,
            None,
            &sessions(&["beta", "selected"]),
        )
        .unwrap();
        assert_eq!(prepared.name, "selected");
        assert!(!prepared.new);
        let ClientToServerMsg::AttachClient { cli_assets, .. } = prepared.opening else {
            panic!("expected an existing attachment");
        };
        assert_eq!(cli_assets.retains_source_on_switch, !headless);
        assert!(cli_assets.cwd.is_none());
    }
}

#[test]
fn terminal_index_switch_to_existing_session_skips_missing_startup_directory() {
    let root = tempfile::tempdir().unwrap();
    let paths =
        yinz_runtime::RuntimePaths::resolve(&yinz_runtime::PathInputs::for_root(root.path()))
            .unwrap();
    let args = TerminalArgs {
        index: Some(0),
        working_directory: Some(root.path().join("removed-project")),
        ..Default::default()
    };
    let target = SessionConnection {
        name: Some("destination".into()),
        ..Default::default()
    };
    let prepared = prepare_connection(
        &paths,
        &args,
        &CliArgs::default(),
        SIZE,
        Some(&target),
        &sessions(&["source", "destination"]),
    )
    .unwrap();
    assert_eq!(prepared.name, "destination");
    assert!(!prepared.new);
    let ClientToServerMsg::AttachClient { cli_assets, .. } = prepared.opening else {
        panic!("expected an existing attachment for the named switch");
    };
    assert!(cli_assets.cwd.is_none());
}

#[test]
fn terminal_index_preserves_the_working_directory_for_a_later_switch() {
    let root = tempfile::tempdir().unwrap();
    let paths =
        yinz_runtime::RuntimePaths::resolve(&yinz_runtime::PathInputs::for_root(root.path()))
            .unwrap();
    let args = TerminalArgs {
        index: Some(1),
        working_directory: Some(root.path().to_owned()),
        ..Default::default()
    };
    let prepared = prepare_connection(
        &paths,
        &args,
        &CliArgs::default(),
        SIZE,
        Some(&SessionConnection::default()),
        &sessions(&["source"]),
    )
    .unwrap();
    let ClientToServerMsg::FirstClientConnected { cli_assets } = prepared.opening else {
        panic!("expected a fresh session for the unnamed switch");
    };
    assert_eq!(cli_assets.cwd, Some(root.path().canonicalize().unwrap()));
}

#[test]
fn terminal_index_switch_to_new_session_prefers_the_target_directory() {
    let root = tempfile::tempdir().unwrap();
    let paths =
        yinz_runtime::RuntimePaths::resolve(&yinz_runtime::PathInputs::for_root(root.path()))
            .unwrap();
    let args = TerminalArgs {
        index: Some(0),
        working_directory: Some(root.path().join("removed-project")),
        ..Default::default()
    };
    let target = SessionConnection {
        cwd: Some(root.path().to_owned()),
        ..Default::default()
    };
    let prepared = prepare_connection(
        &paths,
        &args,
        &CliArgs::default(),
        SIZE,
        Some(&target),
        &sessions(&["source"]),
    )
    .unwrap();
    let ClientToServerMsg::FirstClientConnected { cli_assets } = prepared.opening else {
        panic!("expected a fresh session for the unnamed switch");
    };
    assert_eq!(cli_assets.cwd, target.cwd);
}

#[test]
fn initial_launch_prefers_terminal_name_then_cli_name() {
    let mut args = TerminalArgs {
        session_name: Some("terminal-name".into()),
        ..Default::default()
    };
    let opts = CliArgs {
        session: Some("cli-name".into()),
        ..Default::default()
    };
    for names in [vec![], vec!["existing-a"], vec!["existing-a", "existing-b"]] {
        args.session_name = Some("terminal-name".into());
        assert_eq!(
            select_session_name(&args, &opts, &sessions(&names), None).unwrap(),
            "terminal-name"
        );
        args.session_name = None;
        assert_eq!(
            select_session_name(&args, &opts, &sessions(&names), None).unwrap(),
            "cli-name"
        );
    }
}

#[test]
fn initial_launch_uses_the_only_session_generates_when_empty_and_rejects_ambiguity() {
    let args = TerminalArgs::default();
    let opts = CliArgs::default();
    let name = select_session_name(&args, &opts, &[], None).unwrap();
    yinz_session::sessions::validate_session_name(&name).unwrap();
    assert_eq!(
        select_session_name(&args, &opts, &sessions(&["existing-a"]), None).unwrap(),
        "existing-a"
    );
    let error = select_session_name(&args, &opts, &sessions(&["existing-b", "existing-a"]), None)
        .unwrap_err();
    assert_eq!(
        error.to_string(),
        "Several local sessions are running: existing-a, existing-b. Choose one with \
         `yinz terminal <session>`."
    );
}

#[test]
fn native_session_options_retry_with_root_session_keeps_destination_and_overrides() {
    let opts = parse_native(
        &[
            "yinz",
            "--session",
            "production",
            "terminal",
            "--create",
            "options",
            "--pane-frames",
            "false",
        ]
        .map(std::ffi::OsStr::new),
    );
    let Some(yinz_cli::args::Command::Terminal(args)) = &opts.command else {
        panic!("expected terminal")
    };
    assert!(args.create);
    assert_eq!(args.session_options().unwrap().pane_frames, Some(false));
    assert_eq!(
        select_session_name(args, &opts, &sessions(&["unrelated"]), None).unwrap(),
        "production"
    );
}

#[test]
fn native_session_options_named_empty_child_retry_selects_requested_session() {
    let opts = parse_native(
        &["yinz", "-s", "production", "terminal", "--headless"].map(std::ffi::OsStr::new),
    );
    let Some(yinz_cli::args::Command::Terminal(args)) = &opts.command else {
        panic!("expected terminal")
    };
    assert!(args.headless);
    assert_eq!(
        select_session_name(args, &opts, &sessions(&["options"]), None).unwrap(),
        "production"
    );
}

#[test]
fn native_session_options_ambiguous_retry_keeps_overrides() {
    use std::ffi::OsStr;
    let ranked = sessions(&["options", "another"]);
    let invocation = ["terminal", "options", "--default-mode", "locked"];
    for selector in [None, Some("--session=options")] {
        let argv: Vec<_> = ["yinz"]
            .into_iter()
            .chain(selector)
            .chain(invocation)
            .map(OsStr::new)
            .collect();
        let opts = parse_native(&argv);
        let Some(yinz_cli::args::Command::Terminal(args)) = &opts.command else {
            panic!("expected terminal")
        };
        assert_eq!(
            args.session_options().unwrap().default_mode,
            Some(yinz_types::data::InputMode::Locked)
        );
        let selection = select_session_name(args, &opts, &ranked, None);
        if selector.is_some() {
            assert_eq!(selection.unwrap(), "options");
        } else {
            let message = selection.unwrap_err().to_string();
            assert!(message.contains("another, options"), "{message}");
            assert!(
                message.contains("Add --session=NAME before `terminal` in your original command"),
                "{message}"
            );
        }
    }
}

#[test]
fn missing_session_names_create_and_the_running_sessions() {
    assert_eq!(
        missing_session_message("team demo", &[], &TerminalArgs::default()),
        "Session \"team demo\" does not exist. Create it with `yinz terminal --create 'team demo'`."
    );
    assert_eq!(
        missing_session_message("absent", &sessions(&["b", "a"]), &TerminalArgs::default()),
        "Session \"absent\" does not exist. Create it with `yinz terminal --create absent`. \
         Running sessions: a, b."
    );
}

#[test]
fn handshake_distinguishes_an_incompatible_peer_from_an_unanswered_attachment() {
    let incompatible = Handshake::incompatible(&Endpoint::Local, "team demo").to_string();
    assert!(
        incompatible.contains("did not advertise native negotiation"),
        "{incompatible}"
    );
    assert!(
        incompatible.contains("yinz attach -- 'team demo'"),
        "{incompatible}"
    );
    let unanswered = Handshake::Opening
        .timeout(&Endpoint::Local, "team demo")
        .to_string();
    assert!(
        unanswered.contains("did not answer its native attachment within 10s"),
        "{unanswered}"
    );
    assert!(unanswered.contains("busy or wedged"), "{unanswered}");
    assert!(
        unanswered.contains("yinz attach -- 'team demo'"),
        "{unanswered}"
    );
    assert!(!unanswered.contains("did not advertise"), "{unanswered}");
}

#[test]
fn connection_failures_name_the_session_and_what_to_retry() {
    let path = Path::new("/run/yinz/contract/demo");
    let refused = connect_error(
        "demo",
        path,
        &std::io::Error::from(std::io::ErrorKind::ConnectionRefused),
    )
    .to_string();
    assert!(
        refused.starts_with("could not connect to session \"demo\" at /run/yinz/contract/demo: "),
        "{refused}"
    );
    assert!(!refused.contains("busy or wedged"), "{refused}");
    let timed_out = connect_error(
        "demo",
        path,
        &std::io::Error::from(std::io::ErrorKind::TimedOut),
    )
    .to_string();
    assert!(
        timed_out
            .contains("its server may be busy or wedged; retry, or check `yinz list-sessions`"),
        "{timed_out}"
    );
}

#[test]
fn spawned_server_that_never_binds_reports_the_timeout_and_the_log() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("demo");
    // A real deadline expiry: no server ever binds, so the last attempt fails with NotFound.
    let error = connect_with_deadline(&path, Duration::ZERO, Duration::from_millis(1))
        .expect_err("nothing listens on the socket path");
    assert_eq!(error.last_error().kind(), std::io::ErrorKind::NotFound);
    let message = spawned_server_connect_error(
        "demo",
        &path,
        &error,
        Path::new("/tmp/yinz-1000/yinz-log/yinz.log"),
    )
    .to_string();
    assert!(
        message.starts_with(&format!(
            "session \"demo\" did not start: its new server did not accept connections at {} \
             within 0ns (last error: ",
            path.display()
        )),
        "{message}"
    );
    assert!(
        message.contains("check the log at /tmp/yinz-1000/yinz-log/yinz.log, then retry"),
        "{message}"
    );
    assert!(message.contains("`yinz list-sessions`"), "{message}");
}

#[test]
fn explicit_names_are_validated_for_initial_launch_and_reconnect() {
    let args = TerminalArgs {
        session_name: Some("invalid/name".into()),
        ..Default::default()
    };
    let opts = CliArgs::default();
    assert!(select_session_name(&args, &opts, &[], None).is_err());
    let target = SessionConnection {
        name: Some("invalid/name".into()),
        ..Default::default()
    };
    assert!(select_session_name(&args, &opts, &[], Some(&target)).is_err());
}

fn checkpoint_fixture(layout: Option<&str>) -> (tempfile::TempDir, TerminalArgs, CliArgs) {
    let cache = &yinz_runtime::RuntimePaths::from_process()
        .unwrap()
        .session_info_dir()
        .to_path_buf();
    std::fs::create_dir_all(cache).unwrap();
    let directory = tempfile::Builder::new()
        .prefix("native-checkpoint-")
        .tempdir_in(cache)
        .unwrap();
    let name = directory.path().file_name().unwrap().to_str().unwrap();
    let args = TerminalArgs {
        session_name: Some(name.to_owned()),
        ..Default::default()
    };
    let config = directory.path().join("config.kdl");
    std::fs::write(&config, "load_plugins clear-defaults=true\n").unwrap();
    let opts = CliArgs {
        config: Some(config),
        config_dir: Some(directory.path().to_owned()),
        ..Default::default()
    };
    if let Some(layout) = layout {
        yinz_runtime::session_checkpoint::write_checkpoint(
            directory.path(),
            "",
            &(layout.into(), Default::default()),
        )
        .unwrap();
    }
    (directory, args, opts)
}

const SIZE: Size = Size { rows: 24, cols: 80 };
const SAVED_LAYOUT: &str = "layout { pane command=\"/usr/bin/true\" start_suspended=true; }";
const SUPPLIED_LAYOUT: &str = "layout { pane name=\"supplied\"; }";

#[test]
fn dead_named_sessions_prepare_a_resurrection_handshake_before_spawning() {
    let (_directory, args, mut opts) = checkpoint_fixture(Some(SAVED_LAYOUT));
    let name = SessionName::new(args.session_name.as_ref().unwrap());
    for supplied in [None, Some(SUPPLIED_LAYOUT)] {
        opts.layout_string = supplied.map(str::to_owned);
        // Exercise terminal names, CLI names, and named switches, including their layout override.
        for source in 0..3 {
            let mut args = args.clone();
            let mut opts = opts.clone();
            let target = SessionConnection {
                name: Some(name.clone()),
                layout: supplied.map(|text| LayoutInfo::Stringified(text.into())),
                ..Default::default()
            };
            if source == 1 {
                args.session_name = None;
                opts.session = Some(name.to_string());
            }
            let prepared = prepare_connection(
                &crate::testing::paths(),
                &args,
                &opts,
                SIZE,
                (source == 2).then_some(&target),
                &[],
            )
            .unwrap();
            assert_eq!(prepared.name, name.as_str());
            assert!(prepared.new);
            let ClientToServerMsg::FirstClientConnected { cli_assets } = prepared.opening else {
                panic!("expected resurrection handshake");
            };
            assert_eq!(
                cli_assets.layout,
                Some(LayoutInfo::File(
                    yinz_runtime::RuntimePaths::from_process()
                        .unwrap()
                        .session_layout_cache_file(&name)
                        .display()
                        .to_string(),
                    Default::default(),
                ))
            );
            assert!(!cli_assets.force_run_layout_commands);
            assert!(!cli_assets.checked_native_layout);
            assert!(cli_assets.supports_session_requests);
            // The logical path must resolve the published checkpoint, not a flat layout file.
            let (_, layout) = yinz_config::cli_assets::load_config_and_layout(
                &cli_assets,
                &yinz_runtime::ConfigSearch::empty(),
            )
            .unwrap();
            assert!(format!("{layout:?}").contains("hold_on_start: true"));
        }
    }
}

#[test]
fn missing_checkpoints_keep_normal_new_session_behavior() {
    let (_directory, mut args, mut opts) = checkpoint_fixture(None);
    let error = prepare_connection(&crate::testing::paths(), &args, &opts, SIZE, None, &[])
        .err()
        .unwrap();
    let name = args.session_name.as_deref().unwrap();
    assert_eq!(error.to_string(), missing_session_message(name, &[], &args));
    assert!(error.to_string().contains("--create"));
    args.create = true;
    for supplied in [None, Some(SUPPLIED_LAYOUT)] {
        opts.layout_string = supplied.map(str::to_owned);
        let prepared =
            prepare_connection(&crate::testing::paths(), &args, &opts, SIZE, None, &[]).unwrap();
        assert!(prepared.new);
        let ClientToServerMsg::FirstClientConnected { cli_assets } = prepared.opening else {
            panic!("expected new-session handshake");
        };
        assert!(cli_assets.checked_native_layout);
        assert_eq!(
            cli_assets.layout,
            Some(match supplied {
                Some(text) => LayoutInfo::Stringified(text.into()),
                None => LayoutInfo::BuiltIn("default".into()),
            })
        );
    }
}

#[test]
fn invalid_checkpoints_fail_preparation_even_with_a_supplied_layout() {
    let (_directory, args, mut opts) = checkpoint_fixture(Some("layout { invalid"));
    opts.layout_string = Some(SUPPLIED_LAYOUT.into());
    let error = prepare_connection(&crate::testing::paths(), &args, &opts, SIZE, None, &[])
        .err()
        .unwrap();
    let error = format!("{error:#}");
    assert!(error.contains("load native session checkpoint"), "{error}");
    assert!(
        error.contains("Failed to parse resurrection layout"),
        "{error}"
    );
}

#[cfg(unix)]
#[test]
fn broken_checkpoint_pointers_fail_preparation() {
    let (directory, args, opts) = checkpoint_fixture(None);
    std::os::unix::fs::symlink(".checkpoint-missing", directory.path().join("current")).unwrap();
    let error = prepare_connection(&crate::testing::paths(), &args, &opts, SIZE, None, &[])
        .err()
        .unwrap();
    assert!(format!("{error:#}").contains("current pointer but no lock file"));
}

#[test]
fn running_sessions_attach_without_reading_the_checkpoint_and_keep_focus() {
    let (_directory, args, opts) = checkpoint_fixture(Some("invalid saved layout"));
    let name = args.session_name.as_ref().unwrap();
    let target = SessionConnection {
        name: Some(name.clone().into()),
        tab_position: Some(yinz_types::internal_ids::TabNumber::new(2)),
        pane_id: Some(yinz_types::pane_id::PaneId::Terminal(
            yinz_types::internal_ids::TerminalId::new(3),
        )),
        layout: Some(LayoutInfo::Stringified(SUPPLIED_LAYOUT.into())),
        ..Default::default()
    };
    let prepared = prepare_connection(
        &crate::testing::paths(),
        &args,
        &opts,
        SIZE,
        Some(&target),
        &sessions(&[name]),
    )
    .unwrap();
    assert!(!prepared.new);
    let ClientToServerMsg::AttachClient {
        cli_assets,
        tab_number_to_focus,
        pane_to_focus,
    } = prepared.opening
    else {
        panic!("expected attachment handshake");
    };
    assert_eq!(cli_assets.layout, target.layout);
    assert_eq!(tab_number_to_focus, target.tab_position);
    assert_eq!(pane_to_focus, target.pane_id);
}

#[test]
fn unnamed_switches_start_fresh_and_ignore_startup_names_layouts_and_checkpoints() {
    let (_directory, args, mut opts) = checkpoint_fixture(Some("invalid saved layout"));
    opts.session = args.session_name.clone();
    opts.layout_string = Some("invalid startup layout".into());
    let target = SessionConnection {
        layout: Some(LayoutInfo::Stringified(SUPPLIED_LAYOUT.into())),
        ..Default::default()
    };
    let prepared = prepare_connection(
        &crate::testing::paths(),
        &args,
        &opts,
        SIZE,
        Some(&target),
        &[],
    )
    .unwrap();
    assert!(prepared.new);
    assert_ne!(Some(prepared.name), args.session_name);
    let ClientToServerMsg::FirstClientConnected { cli_assets } = prepared.opening else {
        panic!("expected fresh-session handshake");
    };
    assert_eq!(cli_assets.layout, target.layout);
}

#[cfg(unix)]
#[test]
fn underline_metrics_native_connection_prepares_with_unused_switch_swap() {
    use std::{fs, process::Command};
    use yinz_types::internal_ids::{TabNumber, TerminalId};
    use yinz_types::pane_id::PaneId;

    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().canonicalize().unwrap();
    let config = root.join("config.kdl");
    let startup_layout = root.join("startup.kdl");
    let target_layout = root.join("target.kdl");
    let binding_layout = root.join("binding.kdl");
    let unused_swap = binding_layout.with_extension("swap.kdl");
    fs::write(
        &config,
        format!(
            "layout_dir {:?}\nmouse_mode false\nterminal {{ underline_offset -2; }}\n\
             keybinds {{ normal {{ bind \"Ctrl y\" {{ SwitchSession {{ name \"other\"; layout \"binding\"; }}; }}; }}; }}",
            root.to_str().unwrap()
        ),
    )
    .unwrap();
    fs::write(&startup_layout, "layout { pane; }\npane_frames false").unwrap();
    fs::write(&target_layout, "layout { pane; }\npane_frames true").unwrap();
    fs::write(
        &binding_layout,
        r#"layout { tab name="Binding" { pane; }; }"#,
    )
    .unwrap();
    fs::write(&unused_swap, "swap_tiled_layout { tab { pane; }; }").unwrap();
    // Request a qualifying missing path to also exercise the .kdl fallback.
    let startup_path = startup_layout.with_extension("layout");
    let opts = CliArgs {
        config: Some(config),
        config_dir: Some(root.clone()),
        layout: Some(startup_path.clone()),
        ..Default::default()
    };
    let args = TerminalArgs {
        session_name: Some("startup".into()),
        ..Default::default()
    };
    let target = SessionConnection {
        name: Some("target".into()),
        tab_position: Some(TabNumber::new(2)),
        pane_id: Some(PaneId::Terminal(TerminalId::new(3))),
        layout: Some(LayoutInfo::File(
            target_layout.display().to_string(),
            Default::default(),
        )),
        cwd: Some(root.clone()),
    };
    let sessions = sessions(&["startup", "target"]);

    for input in ["regular", "absent", "fifo"] {
        match input {
            "absent" => fs::remove_file(&unused_swap).unwrap(),
            "fifo" => assert!(Command::new("mkfifo")
                .arg(&unused_swap)
                .status()
                .unwrap()
                .success()),
            _ => {},
        }
        for (switch, name, expected_layout) in [
            (None, "startup", &startup_layout),
            (Some(&target), "target", &target_layout),
        ] {
            let prepared = prepare_connection(
                &crate::testing::paths(),
                &args,
                &opts,
                SIZE,
                switch,
                &sessions,
            )
            .unwrap();
            assert_eq!(prepared.name, name);
            assert!(!prepared.new);
            let ClientToServerMsg::AttachClient {
                cli_assets,
                tab_number_to_focus,
                pane_to_focus,
            } = prepared.opening
            else {
                panic!("expected attach handshake for {name}");
            };
            let Some(LayoutInfo::File(path, metadata)) = cli_assets.layout else {
                panic!("expected a file layout in the {name} handshake");
            };
            assert!(cli_assets.retains_source_on_switch);
            assert_eq!(Path::new(&path), expected_layout);
            assert_eq!(metadata.tabs.len(), 1);
            assert_eq!(
                tab_number_to_focus,
                switch.and_then(|target| target.tab_position)
            );
            assert_eq!(pane_to_focus, switch.and_then(|target| target.pane_id));
            assert_eq!(
                cli_assets.cwd.as_ref(),
                switch.and_then(|target| target.cwd.as_ref())
            );
            assert_eq!(cli_assets.terminal_window_size, SIZE);
            let options = cli_assets.configuration_options.unwrap();
            assert_eq!(options.pane_frames, Some(switch.is_some()));
            assert_eq!(options.mouse_mode, Some(false));
        }
    }
}

#[cfg(unix)]
#[test]
fn underline_metrics_native_connection_refuses_unusable_selected_layout_inputs() {
    use std::{fs, os::unix::fs::symlink, process::Command};

    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().canonicalize().unwrap();
    let config = root.join("config.kdl");
    let selected = root.join("selected.kdl");
    let swap = selected.with_extension("swap.kdl");
    let contents = root.join("preview.txt");
    let pipe = root.join("pipe");
    assert!(Command::new("mkfifo")
        .arg(&pipe)
        .status()
        .unwrap()
        .success());
    fs::write(
        &config,
        format!(
            "layout_dir {:?}\nterminal {{ underline_thickness 3; }}",
            root.to_str().unwrap()
        ),
    )
    .unwrap();
    let opts = CliArgs {
        config: Some(config),
        config_dir: Some(root),
        layout: Some(selected.clone()),
        ..Default::default()
    };
    let args = TerminalArgs {
        session_name: Some("selected".into()),
        ..Default::default()
    };
    let sessions = sessions(&["selected"]);
    let prepare = |opts: &CliArgs| {
        prepare_connection(&crate::testing::paths(), &args, opts, SIZE, None, &sessions)
    };
    let assert_refused = |opts: &CliArgs, path: &Path| {
        let Err(error) = prepare(opts) else {
            panic!("expected preparation to refuse {}", path.display());
        };
        let error = format!("{error:#}");
        for expected in [
            path.to_str().unwrap(),
            "not a regular file",
            "Restore a readable regular file",
        ] {
            assert!(error.contains(expected), "{error}");
        }
    };

    symlink(&pipe, &selected).unwrap();
    assert_refused(&opts, &selected);
    fs::remove_file(&selected).unwrap();
    fs::write(&selected, "layout { pane; }").unwrap();
    assert!(prepare(&opts).is_ok());
    assert!(Command::new("mkfifo")
        .arg(&swap)
        .status()
        .unwrap()
        .success());
    assert_refused(&opts, &swap);
    fs::remove_file(&swap).unwrap();
    assert!(prepare(&opts).is_ok());

    fs::write(&selected, "layout { pane contents_file=\"preview.txt\"; }").unwrap();
    symlink(&pipe, &contents).unwrap();
    assert_refused(&opts, &contents);
    fs::remove_file(&contents).unwrap();
    fs::write(&contents, "preview").unwrap();
    assert!(prepare(&opts).is_ok());
}

#[cfg(unix)]
#[test]
fn checked_native_preparation_and_server_loader_agree_on_bare_default() {
    use std::{fs, process::Command};

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let layouts = root.join("layouts");
    fs::create_dir(&layouts).unwrap();
    let main = root.join("config.kdl");
    fs::write(
        &main,
        "terminal { underline_thickness 2; }\npane_frames true",
    )
    .unwrap();
    let collision = layouts.join("default");
    let kdl = collision.with_extension("kdl");
    let args = TerminalArgs {
        create: true,
        session_name: Some("native".into()),
        ..Default::default()
    };
    let files = [(&collision, "Extensionless", 4), (&kdl, "WithExtension", 6)];
    let write = |path: &Path, tab: &str, thickness: i32| {
        fs::write(path, format!("layout {{ tab name=\"{tab}\" {{ pane; }}; }}\nterminal {{ underline_thickness {thickness}; }}\npane_frames false")).unwrap();
    };
    let opts = |layout| CliArgs {
        config_dir: Some(root.clone()),
        config: Some(main.clone()),
        layout,
        ..Default::default()
    };
    let prepare =
        |opts: &CliArgs| prepare_connection(&crate::testing::paths(), &args, opts, SIZE, None, &[]);
    let check = |layout, expected_file: Option<(&Path, &str, i32)>| {
        let ClientToServerMsg::FirstClientConnected { cli_assets } =
            prepare(&opts(layout)).unwrap().opening
        else {
            panic!("expected first-client handshake");
        };
        assert!(cli_assets.checked_native_layout);
        assert!(cli_assets.retains_source_on_switch);
        let (config, layout) = yinz_config::cli_assets::load_config_and_layout(
            &cli_assets,
            &yinz_runtime::ConfigSearch::empty(),
        )
        .unwrap();
        let options = cli_assets.configuration_options.unwrap();
        if let Some((expected_path, tab, thickness)) = expected_file {
            let Some(LayoutInfo::File(path, metadata)) = cli_assets.layout else {
                panic!("expected {expected_path:?}");
            };
            assert_eq!(Path::new(&path), expected_path);
            assert_eq!(metadata.tabs[0].name.as_deref(), Some(tab));
            assert_eq!(layout.tabs[0].0.as_deref(), Some(tab));
            assert_eq!(config.terminal.underline_thickness, Some(thickness));
            assert_eq!(options.pane_frames, Some(false));
        } else {
            assert_eq!(
                cli_assets.layout,
                Some(LayoutInfo::BuiltIn("default".into()))
            );
            assert_eq!(layout, yinz_config::layout::default_layout_asset().unwrap());
            assert_eq!(config.terminal.underline_thickness, Some(2));
            assert_eq!(options.pane_frames, Some(true));
        }
    };

    write(files[0].0, files[0].1, files[0].2);
    for bare in [None, Some("default".into())] {
        check(bare, None);
    }
    check(
        Some(collision.clone()),
        Some((&collision, "Extensionless", 4)),
    );
    write(files[1].0, files[1].1, files[1].2);
    check(None, Some((&collision, "Extensionless", 4)));
    fs::remove_file(&collision).unwrap();
    check(Some("default".into()), Some((&kdl, "WithExtension", 6)));
    check(
        Some(collision.with_extension("missing")),
        Some((&kdl, "WithExtension", 6)),
    );
    fs::remove_file(&kdl).unwrap();

    assert!(Command::new("mkfifo")
        .arg(&collision)
        .status()
        .unwrap()
        .success());
    for bare in [None, Some("default".into())] {
        check(bare, None);
    }
    let error = prepare(&opts(Some(collision.clone()))).err().unwrap();
    assert!(format!("{error:#}").contains(collision.to_str().unwrap()));
    assert!(format!("{error:#}").contains("not a regular file"));
}

/// A forwarded connection keeps the write bound its opener chose after the opening and the
/// native offer: bounded for a recoverable window, unbounded for headless captures and
/// transport-supplied forwards.
#[cfg(unix)]
#[test]
fn forwarded_writes_keep_the_bound_their_opener_chose() {
    use interprocess::os::unix::uds_local_socket::Stream as UnixLocal;
    use yinz_client::remote_recovery::WRITE_TIMEOUT;

    for write_timeout in [None, Some(WRITE_TIMEOUT)] {
        let (local, _peer) = std::os::unix::net::UnixStream::pair().unwrap();
        let socket = local.try_clone().unwrap();
        // Both exchanges temporarily install a deadline shorter than the bounded policy.
        let exchange = WRITE_TIMEOUT / 2;
        let connection = forwarded(
            UnixLocal::from(local).into(),
            Some("host".into()),
            None,
            "work".into(),
            &TerminalArgs::default(),
            &Default::default(),
            Size { rows: 2, cols: 10 },
            Limits {
                write_timeout,
                staged_until: Some(Instant::now() + exchange),
            },
            Participation::Declined,
        )
        .unwrap();
        assert_eq!(connection.write_timeout, write_timeout);
        assert_eq!(
            socket.write_timeout().unwrap(),
            write_timeout,
            "after opening"
        );
        let mut handshake = Handshake::default();
        let advertised = ServerToClientMsg::Connected {
            native_render_revision: Some(caps::REVISION),
            warp_companions: false,
            warp_held_terminals: false,
            warp_agent_tracking: false,
            warp_pane_metadata: false,
            warp_terminal_state: 0,
            signal_quit: true,
            window_visibility: false,
            update_protocol: 0,
            server_version: String::new(),
            server_host: String::new(),
        };
        assert!(handshake
            .control(
                &advertised,
                &connection.endpoint,
                &connection.name,
                &connection.sender,
                Instant::now() + exchange,
                connection.write_timeout,
            )
            .unwrap());
        assert_eq!(
            socket.write_timeout().unwrap(),
            write_timeout,
            "after the offer"
        );
    }
}

#[test]
fn native_update_advertisement_stays_disabled_for_all_graphical_openings() {
    use interprocess::os::unix::uds_local_socket::Stream;
    let args = TerminalArgs::default();
    let (local, peer) = std::os::unix::net::UnixStream::pair().unwrap();
    let _connection = forwarded(
        Stream::from(local).into(),
        None,
        None,
        "remote".into(),
        &args,
        &Default::default(),
        args.opening_size(),
        Limits::default(),
        Participation::Declined,
    )
    .unwrap();
    let mut peer = IpcReceiverWithContext::<ClientToServerMsg>::new(Stream::from(peer).into());
    peer.set_recv_timeout(Some(Duration::from_secs(3))).unwrap();
    let (
        ClientToServerMsg::AttachClient {
            cli_assets: forwarded,
            ..
        },
        _,
    ) = peer.recv_client_msg().msg().unwrap()
    else {
        panic!("expected forwarded AttachClient");
    };
    assert!(forwarded.native_update.is_none() && forwarded.native_resume.is_none());
    assert!(!forwarded.supports_in_place_update && !forwarded.supports_source_update);
    assert!(
        forwarded.native_participant.is_none(),
        "a forwarded window never participates in in-place update"
    );
    for new in [false, true] {
        let opening = yinz_client::native_first_message(
            &crate::testing::paths(),
            &Default::default(),
            &Default::default(),
            &Default::default(),
            None,
            None,
            None,
            args.opening_size(),
            new,
            true,
            false,
            None,
        );
        let assets = match opening {
            ClientToServerMsg::FirstClientConnected { cli_assets } if new => cli_assets,
            ClientToServerMsg::AttachClient { cli_assets, .. } if !new => cli_assets,
            _ => panic!("unexpected native opening"),
        };
        assert!(assets.native_update.is_none() && assets.native_resume.is_none());
        assert!(!assets.supports_in_place_update && !assets.supports_source_update);
        assert_eq!(assets.over_ssh, Some(false));
    }
}

/// Only a participant forward to a known host advertises remote participation (#260); an
/// embedder's forward, a forward without a host and a headless capture decline.
#[test]
fn native_forwarded_participant_opening_advertises_remote_participation() {
    use interprocess::os::unix::uds_local_socket::Stream;
    let opening = |host: Option<&str>, headless: bool, participation: Participation| {
        let args = TerminalArgs {
            headless,
            ..Default::default()
        };
        let (local, peer) = std::os::unix::net::UnixStream::pair().unwrap();
        let _connection = forwarded(
            Stream::from(local).into(),
            host.map(str::to_owned),
            None,
            "work".into(),
            &args,
            &Default::default(),
            args.opening_size(),
            Limits::default(),
            participation,
        )
        .unwrap();
        let mut peer = IpcReceiverWithContext::<ClientToServerMsg>::new(Stream::from(peer).into());
        peer.set_recv_timeout(Some(Duration::from_secs(3))).unwrap();
        let (ClientToServerMsg::AttachClient { cli_assets, .. }, _) =
            peer.recv_client_msg().msg().unwrap()
        else {
            panic!("expected forwarded AttachClient");
        };
        cli_assets
    };
    let participant = opening(Some("box"), false, Participation::Participant);
    assert_eq!(
        participant.native_participant,
        Some(yinz_types::update_client::NATIVE_PARTICIPANT_REVISION)
    );
    assert!(participant.supports_source_update && participant.native_remote);
    assert_eq!(participant.over_ssh, Some(true));
    assert!(
        !participant.supports_in_place_update && participant.native_update.is_none(),
        "a remote window never advertises the terminal client's in-place update"
    );
    for declined in [
        opening(Some("box"), false, Participation::Declined),
        opening(None, false, Participation::Participant),
        opening(Some("box"), true, Participation::Participant),
    ] {
        assert!(declined.native_participant.is_none());
        assert!(!declined.supports_source_update && !declined.native_remote);
        assert_eq!(declined.over_ssh, Some(true), "still an SSH forward");
    }
}

/// Whether a window is remote does not depend on whether it takes part in updates.
#[test]
fn over_ssh_is_set_by_every_native_opening() {
    use interprocess::os::unix::uds_local_socket::Stream;
    let headless = TerminalArgs {
        headless: true,
        ..Default::default()
    };
    let windowed = TerminalArgs::default();
    for (host, over_quic, args, participation) in [
        (
            Some("box"),
            Some(true),
            &windowed,
            Participation::Participant,
        ),
        (Some("box"), Some(false), &windowed, Participation::Declined),
        (Some("box"), Some(true), &headless, Participation::Declined),
        (None, None, &windowed, Participation::Declined),
    ] {
        let (local, peer) = std::os::unix::net::UnixStream::pair().unwrap();
        let _connection = forwarded(
            Stream::from(local).into(),
            host.map(str::to_owned),
            over_quic,
            "work".into(),
            args,
            &Default::default(),
            args.opening_size(),
            Limits::default(),
            participation,
        )
        .unwrap();
        let mut peer = IpcReceiverWithContext::<ClientToServerMsg>::new(Stream::from(peer).into());
        peer.set_recv_timeout(Some(Duration::from_secs(3))).unwrap();
        let Some((ClientToServerMsg::AttachClient { cli_assets, .. }, _)) =
            peer.recv_client_msg().msg()
        else {
            panic!("expected forwarded AttachClient");
        };
        assert_eq!(cli_assets.over_ssh, Some(true), "{host:?}");
        assert_eq!(cli_assets.over_quic, over_quic, "{host:?}");
    }
    for (new, participant) in [(false, false), (false, true), (true, false), (true, true)] {
        let (ClientToServerMsg::FirstClientConnected { cli_assets }
        | ClientToServerMsg::AttachClient { cli_assets, .. }) = yinz_client::native_first_message(
            &crate::testing::paths(),
            &Default::default(),
            &Default::default(),
            &Default::default(),
            None,
            None,
            None,
            windowed.opening_size(),
            new,
            true,
            participant,
            None,
        )
        else {
            panic!("unexpected native opening");
        };
        assert_eq!(cli_assets.over_ssh, Some(false));
        assert_eq!(cli_assets.over_quic, None);
    }
}

/// A palette waits for the answer of a client that advertises session requests, so only the runs
/// that answer them may.
#[test]
fn only_interactive_openings_advertise_session_requests() {
    use interprocess::os::unix::uds_local_socket::Stream;
    let root = tempfile::tempdir().unwrap();
    let paths =
        yinz_runtime::RuntimePaths::resolve(&yinz_runtime::PathInputs::for_root(root.path()))
            .unwrap();
    let running = sessions(&["source", "running"]);
    let switch = |name: &str| SessionConnection {
        name: Some(name.into()),
        ..Default::default()
    };
    let interactive = TerminalArgs::default();
    let headless = TerminalArgs {
        headless: true,
        ..Default::default()
    };
    let recorded = TerminalArgs {
        record: Some(root.path().join("frames")),
        ..Default::default()
    };
    let limited = TerminalArgs {
        duration_secs: Some(60),
        ..Default::default()
    };
    for (run, args, expected) in [
        ("interactive", interactive, true),
        ("headless", headless, false),
        ("recorded", recorded, false),
        ("duration-limited", limited, false),
    ] {
        for (opening, name, target, new) in [
            ("new", "missing", None, true),
            ("attached", "running", None, false),
            ("switched", "source", Some(switch("running")), false),
            ("switched to a new", "source", Some(switch("missing")), true),
        ] {
            let args = TerminalArgs {
                session_name: Some(name.into()),
                create: true,
                ..args.clone()
            };
            // An embedder's window answers them too, and takes no part in updates.
            for participation in [Participation::Participant, Participation::Declined] {
                let prepared = prepare_participant_connection(
                    &paths,
                    &args,
                    &CliArgs::default(),
                    SIZE,
                    target.as_ref(),
                    &running,
                    participation,
                )
                .unwrap();
                let assets = match prepared.opening {
                    ClientToServerMsg::FirstClientConnected { cli_assets } if new => cli_assets,
                    ClientToServerMsg::AttachClient { cli_assets, .. } if !new => cli_assets,
                    other => panic!("{run}, {opening}: unexpected opening {other:?}"),
                };
                assert_eq!(assets.supports_remote_session_listing, expected);
                assert_eq!(assets.supports_reserved_local_bookmark, expected);
                assert_eq!(
                    assets.supports_session_requests, expected,
                    "{run}, {opening} session, {participation:?}"
                );
                assert_eq!(
                    assets.defer_cli_switch,
                    args.headless || target.is_some(),
                    "{run}, {opening} session, {participation:?}"
                );
            }
        }
        for (host, participation) in [
            (Some("box"), Participation::Participant),
            (Some("box"), Participation::Declined),
            (None, Participation::Declined),
        ] {
            let (local, peer) = std::os::unix::net::UnixStream::pair().unwrap();
            let _connection = forwarded(
                Stream::from(local).into(),
                host.map(str::to_owned),
                None,
                "work".into(),
                &args,
                &Default::default(),
                SIZE,
                Limits::default(),
                participation,
            )
            .unwrap();
            let mut peer =
                IpcReceiverWithContext::<ClientToServerMsg>::new(Stream::from(peer).into());
            peer.set_recv_timeout(Some(yinz_test_support::default_timeout()))
                .unwrap();
            let Some((ClientToServerMsg::AttachClient { cli_assets, .. }, _)) =
                peer.recv_client_msg().msg()
            else {
                panic!("{run}: expected a forwarded AttachClient");
            };
            assert_eq!(cli_assets.supports_remote_session_listing, expected);
            assert_eq!(cli_assets.supports_reserved_local_bookmark, expected);
            assert_eq!(
                cli_assets.supports_session_requests, expected,
                "{run}, forwarded from {host:?}, {participation:?}"
            );
            assert_eq!(cli_assets.defer_cli_switch, args.headless);
        }
    }
}

#[test]
fn native_resurrection_locked_recheck_decides_from_the_current_endpoint() {
    use interprocess::os::unix::uds_local_socket::Stream;
    use std::{
        io::{Read, Write},
        os::unix::{fs::MetadataExt, net::UnixListener},
    };
    // Fragment a valid Connected after its length prefix or in the prefix itself.
    let pair = std::os::unix::net::UnixStream::pair().unwrap();
    let mut writer = IpcSenderWithContext::<ServerToClientMsg>::new(Stream::from(pair.0).into());
    writer
        .send_server_msg(ServerToClientMsg::Connected {
            native_render_revision: Some(caps::REVISION),
            server_version: "test".repeat(40),
            warp_companions: false,
            warp_held_terminals: false,
            warp_agent_tracking: false,
            warp_pane_metadata: false,
            warp_terminal_state: 0,
            signal_quit: false,
            window_visibility: false,
            update_protocol: 0,
            server_host: String::new(),
        })
        .unwrap();
    drop(writer);
    let mut packet = vec![];
    let mut peer = pair.1;
    peer.read_to_end(&mut packet).unwrap();
    for (split, timely) in [(1, true), (1, false), (6, false)] {
        let root = tempfile::tempdir_in("/tmp").unwrap();
        let paths =
            yinz_runtime::RuntimePaths::resolve(&yinz_runtime::PathInputs::for_root(root.path()))
                .unwrap();
        let name = "locked";
        let path = paths.socket_dir().join(name);
        std::fs::create_dir_all(paths.socket_dir()).unwrap();
        let before = probe_named(&paths, name, None).unwrap();
        assert!(before == NamedEndpoint::Missing);
        let listener = UnixListener::bind(&path).unwrap();
        let inode = path.metadata().unwrap().ino();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut probe = IpcReceiverWithContext::<ClientToServerMsg>::new(
                    Stream::from(stream.try_clone().unwrap()).into(),
                );
                assert!(matches!(
                    probe.recv_client_msg().msg(),
                    Some((ClientToServerMsg::ConnStatus, _))
                ));
                stream.write_all(&packet[..split]).unwrap();
                if timely {
                    stream.write_all(&packet[split..]).unwrap();
                } else {
                    // Timing is the contract under test. Progress arrives within each per-read
                    // timeout but a complete frame would take longer than the probe budget.
                    for byte in &packet[split..] {
                        std::thread::park_timeout(Duration::from_millis(25));
                        if stream.write_all(&[*byte]).is_err() {
                            break;
                        }
                    }
                }
            });
            let args = TerminalArgs {
                session_name: Some(name.into()),
                force_run_commands: true,
                create: true,
                ..Default::default()
            };
            let error = connect_named(
                &paths,
                &args,
                &CliArgs::default(),
                SIZE,
                name,
                None,
                before,
                Participation::Declined,
            )
            .err()
            .unwrap();
            let detail = format!("{error:#}");
            assert!(
                detail.contains(if timely {
                    "already responding"
                } else {
                    "not responding yet"
                }),
                "{detail}"
            );
            assert!(detail.contains("yinz terminal -- locked"), "{detail}");
            assert!(yinz_ipc::session_ownership::lock_creation(&path, Instant::now()).is_ok());
            assert_eq!(path.metadata().unwrap().ino(), inode);
        });
    }
}

#[test]
fn native_resurrection_force_never_follows_a_switch_even_to_the_launch_name() {
    let (_root, mut args, opts) = checkpoint_fixture(Some(SAVED_LAYOUT));
    let target = SessionConnection {
        name: args.session_name.clone().map(Into::into),
        ..Default::default()
    };
    args.force_run_commands = true;
    for same in [true, false] {
        if !same {
            args.session_name = Some("other-source".into());
        }
        let result = prepare_connection(
            &crate::testing::paths(),
            &args,
            &opts,
            SIZE,
            Some(&target),
            &[],
        )
        .unwrap();
        let ClientToServerMsg::FirstClientConnected { cli_assets } = result.opening else {
            panic!("expected checkpoint opening")
        };
        assert!(!cli_assets.force_run_layout_commands && !cli_assets.checked_native_layout);
        assert!(
            matches!(cli_assets.layout,Some(LayoutInfo::File(path,_)) if path.ends_with(&format!("{}/session-layout.kdl",target.name.as_ref().unwrap())))
        );
        assert!(result.launch.is_none());
    }
}

#[test]
fn native_resurrection_rejects_unrepresentable_checkpoint_path() {
    use std::os::unix::ffi::OsStringExt;
    let root = tempfile::tempdir().unwrap();
    let mut inputs = yinz_runtime::PathInputs::for_root(root.path());
    inputs.test_cache_dir = Some(
        root.path()
            .join(std::ffi::OsString::from_vec(b"cache-\xff".to_vec())),
    );
    let paths = yinz_runtime::RuntimePaths::resolve(&inputs).unwrap();
    let error = selected_checkpoint(&paths, "target", Default::default()).unwrap_err();
    assert!(format!("{error:#}").contains("UTF-8 representable cache/checkpoint path"));
}

#[test]
fn named_opening_carries_the_main_and_layers_from_checked_selection() {
    let root = tempfile::tempdir().unwrap();
    let inputs = yinz_runtime::PathInputs::for_root(root.path());
    let paths = yinz_runtime::RuntimePaths::resolve(&inputs).unwrap();
    let args = TerminalArgs {
        session_name: Some("bound".into()),
        create: true,
        ..Default::default()
    };
    for present in [false, true] {
        let home = paths.config().home_config_dir().unwrap();
        let platform = &inputs.project_config_dir;
        if present {
            std::fs::create_dir_all(platform.join("config.d")).unwrap();
            std::fs::write(platform.join("config.kdl"), "mouse_mode false").unwrap();
        }
        let prepared =
            prepare_connection(&paths, &args, &CliArgs::default(), SIZE, None, &[]).unwrap();
        let selection = prepared.launch.unwrap();
        let dir = if present { platform } else { &home };
        assert_eq!(selection.config.main, Some(dir.join("config.kdl")));
        assert_eq!(selection.config.layers.as_ref(), Some(dir));
        assert_eq!(selection.config.required, present);
        let ClientToServerMsg::FirstClientConnected { cli_assets } = prepared.opening else {
            panic!("expected fresh opening");
        };
        assert_eq!(cli_assets.config_file_path, selection.config.main);
        assert_eq!(cli_assets.config_dir, selection.config.layers);
        assert!(!cli_assets.force_run_layout_commands);
        assert!(!home.exists());
    }
}

#[test]
fn named_explicit_config_keeps_relative_repository_base_on_client_and_server() {
    use yinz_cli::setup::Setup;
    use yinz_types::input::layout::RunPluginLocation;
    let root = tempfile::tempdir().unwrap();
    let paths =
        yinz_runtime::RuntimePaths::resolve(&yinz_runtime::PathInputs::for_root(root.path()))
            .unwrap();
    let project = root.path().join("project");
    std::fs::create_dir(&project).unwrap();
    let main = project.join("config.kdl");
    std::fs::write(
        &main,
        r#"plugins { base repo="./tools" entrypoint="plugin.kdl"; }"#,
    )
    .unwrap();
    let opts = CliArgs {
        config: Some(main),
        layout_string: Some(
            r#"plugins { panel repo="./panel-tools" entrypoint="plugin.kdl"; }
layout { pane; }"#
                .into(),
        ),
        ..Default::default()
    };
    let args = TerminalArgs {
        session_name: Some("named".into()),
        create: true,
        ..Default::default()
    };
    let prepared = prepare_connection(&paths, &args, &opts, SIZE, None, &[]).unwrap();
    let ClientToServerMsg::FirstClientConnected { cli_assets } = prepared.opening else {
        panic!("expected fresh opening");
    };
    assert_eq!(cli_assets.config_dir, paths.config().home_config_dir());
    let ((client, ..), _) = Setup::named_connection_config(&opts, &paths).unwrap();
    let (checked, ..) = Setup::native_connection_config(&opts, &paths).unwrap();
    // A layer created after client selection must be re-read without moving the repository base.
    let overlays = cli_assets.config_dir.as_ref().unwrap().join("config.d");
    std::fs::create_dir_all(&overlays).unwrap();
    std::fs::write(overlays.join("latest.kdl"), "mouse_mode false").unwrap();
    let (server, _, _) =
        yinz_config::cli_assets::load_named_startup(&cli_assets, &prepared.launch.unwrap())
            .unwrap();
    assert_eq!(server.options.mouse_mode, Some(false));
    for (name, leaf) in [("base", "tools"), ("panel", "panel-tools")] {
        let location = &checked.plugins.aliases[name].location;
        let RunPluginLocation::Git(plugin) = location else {
            panic!("expected Git alias")
        };
        assert_eq!(std::path::Path::new(&plugin.repo), project.join(leaf));
        assert_eq!(&client.plugins.aliases[name].location, location);
        assert_eq!(&server.plugins.aliases[name].location, location);
    }
}

#[test]
fn native_participant_marks_local_first_and_switched_openings_only() {
    let root = tempfile::tempdir().unwrap();
    let paths =
        yinz_runtime::RuntimePaths::resolve(&yinz_runtime::PathInputs::for_root(root.path()))
            .unwrap();
    let switch = SessionConnection {
        name: Some("destination".into()),
        ..Default::default()
    };
    let named = TerminalArgs {
        session_name: Some("destination".into()),
        ..Default::default()
    };
    let available = sessions(&["source", "destination"]);
    for (args, target) in [(&named, None), (&TerminalArgs::default(), Some(&switch))] {
        for (participation, expected) in [
            (
                Participation::Participant,
                Some(yinz_types::update_client::NATIVE_PARTICIPANT_REVISION),
            ),
            (Participation::Declined, None),
        ] {
            let prepared = prepare_participant_connection(
                &paths,
                args,
                &CliArgs::default(),
                SIZE,
                target,
                &available,
                participation,
            )
            .unwrap();
            let ClientToServerMsg::AttachClient { cli_assets, .. } = prepared.opening else {
                panic!("expected an attachment to the existing session");
            };
            assert_eq!(cli_assets.native_participant, expected);
            // Participation is its own revision: never ANSI exec or a resume. Source updates
            // follow participation (#259).
            assert!(!cli_assets.supports_in_place_update);
            assert_eq!(
                cli_assets.supports_source_update,
                expected.is_some(),
                "{participation:?}"
            );
            assert!(cli_assets.native_update.is_none() && cli_assets.native_resume.is_none());
        }
    }
    let headless = TerminalArgs {
        session_name: Some("destination".into()),
        headless: true,
        ..Default::default()
    };
    let prepared = prepare_participant_connection(
        &paths,
        &headless,
        &CliArgs::default(),
        SIZE,
        None,
        &available,
        Participation::Participant,
    )
    .unwrap();
    let ClientToServerMsg::AttachClient { cli_assets, .. } = prepared.opening else {
        panic!("expected a headless attachment");
    };
    assert!(
        cli_assets.native_participant.is_none() && !cli_assets.supports_source_update,
        "a headless capture never participates"
    );
    assert_eq!(
        Participation::of(&Handshake::Opening),
        Participation::Declined,
        "forwarded, embedded, recording and remote openings use the plain handshake"
    );
    assert_eq!(
        Participation::of(&Handshake::CaptureOpening { input_acks: false }),
        Participation::Participant
    );
}

#[test]
fn render_compression_thresholds_and_independent_frames() {
    use yinz_runtime::render_compression::{decode, encode};
    for len in [116, 117, 4096] {
        let raw = vec![4; len];
        let mut frame = raw.clone();
        encode(&mut frame);
        assert_eq!(frame != raw, len >= 117);
        assert_eq!(decode(frame, true).unwrap(), raw);
    }
    let mut seed = 1u32;
    let mut data: Vec<_> = (0..512)
        .map(|_| {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            (seed >> 24) as u8
        })
        .collect();
    let mut noisy = data.clone();
    encode(&mut noisy);
    assert_eq!(noisy, data);
    // Vary the repetitive suffix across the framing break-even point.
    let mut smallest = usize::MAX;
    let noise = data.len();
    data.resize(noise + 100, 0);
    for end in noise + 1..=data.len() {
        let data = &data[..end];
        let mut frame = data.to_vec();
        encode(&mut frame);
        if frame != data {
            smallest = smallest.min(data.len() - frame.len());
            assert_eq!(decode(frame, true).unwrap(), data);
        }
    }
    assert_eq!(smallest, 16);
}

#[test]
fn render_compression_validates_before_applying() {
    use yinz_types::structured_render::{FrameBuilder, WireCell};
    let mut builder = FrameBuilder::new(80, 24, 37);
    builder.push_row(0, 0, &[WireCell::BLANK; 80]);
    let raw = builder.finish();
    let mut frame = raw.clone();
    yinz_runtime::render_compression::encode(&mut frame);
    assert_eq!(frame[0], 0);
    assert!(Handshake::Opening.render_frame(frame.clone()).is_err());
    let mut agreement = caps::Agreement::default();
    assert!(Handshake::Selected(agreement.clone(), None)
        .render_frame(frame.clone())
        .is_err());
    agreement.features |= caps::QUIC_ZSTD;
    let selected = Handshake::Selected(agreement, None);
    assert_eq!(selected.render_frame(frame.clone()).unwrap(), raw);
    assert_eq!(selected.render_frame(raw.clone()).unwrap(), raw);
    for end in 1..frame.len() {
        assert!(selected.render_frame(frame[..end].to_vec()).is_err());
    }
    for index in [1, 2, 6, 14, 18, frame.len() - 1] {
        let mut invalid = frame.clone();
        invalid[index] ^= 1;
        assert!(selected.render_frame(invalid).is_err());
    }
    for extra in [&[1][..], &frame[14..]] {
        let mut invalid = frame.clone();
        invalid.extend_from_slice(extra);
        assert!(selected.render_frame(invalid).is_err());
    }
    let oversized = (yinz_ipc::MAX_IPC_FRAME_LEN + 1) as u32;
    frame[2..6].copy_from_slice(&oversized.to_le_bytes());
    let error = selected.render_frame(frame).unwrap_err();
    assert_eq!(
        error.root_cause().to_string(),
        format!("invalid decoded render length {oversized}")
    );
}
