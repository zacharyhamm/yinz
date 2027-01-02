use crate::actions::PathResolution;

#[test]
fn attach_accepts_the_documented_create_background_flags() {
    for flag in ["--create-background", "-b"] {
        let args = try_parse_cli(["yinz", "attach", flag, "scratch"]).unwrap();
        assert!(matches!(
            args.command,
            Some(Command::Sessions(Sessions::Attach {
                session_name: Some(name),
                create_background: true,
                create: false,
                ..
            })) if name == "scratch"
        ));
    }
}

#[test]
fn completion_shells_accept_mixed_case_and_keep_their_serialized_spelling() {
    for name in ["bash", "elvish", "fish", "zsh"] {
        let cli = try_parse_cli([
            "yinz",
            "setup",
            "--generate-completion",
            &name.to_uppercase(),
        ])
        .unwrap();
        let Some(Command::Setup(setup)) = cli.command else {
            panic!("expected setup")
        };
        assert_eq!(
            serde_json::to_value(setup).unwrap()["generate_completion"],
            name
        );
    }
    let unknown = try_parse_cli(["yinz", "setup", "--generate-completion", "bogus"]).unwrap_err();
    assert_eq!(unknown.kind(), clap::error::ErrorKind::InvalidValue);
}

#[test]
fn native_session_options_keep_literal_targets_and_native_flags() {
    for (tail, name, create, headless) in [
        (&["--create", "options"][..], "options", true, false),
        (&["options", "--create"], "options", true, false),
        (&["options", "--headless"], "options", false, true),
        (&["--create", "--", "options"], "options", true, false),
        (&["--", "-dev"], "-dev", false, false),
        (&["help"], "help", false, false),
    ] {
        let cli = try_parse_cli(
            ["yinz", "--session=fallback", "terminal"]
                .iter()
                .chain(tail)
                .copied(),
        )
        .unwrap();
        let Some(Command::Terminal(args)) = cli.command else {
            panic!("expected terminal")
        };
        assert_eq!(args.session_name.as_deref(), Some(name));
        assert!(args.options.is_none());
        assert_eq!((args.create, args.headless), (create, headless));
    }
    for tail in [["--index", "0", "options"], ["options", "--index", "0"]] {
        let error = try_parse_cli(["yinz", "terminal"].into_iter().chain(tail)).unwrap_err();
        assert_eq!(error.kind(), clap::error::ErrorKind::ArgumentConflict);
        assert_terminal_index_usage(&error.to_string());
    }
}

#[test]
fn native_session_options_literal_parent_diagnostics() {
    use clap::error::ErrorKind;
    for flag in ["-h", "--help"] {
        let help = try_parse_cli(["yinz", "terminal", "options", "--create", flag]).unwrap_err();
        let expected = try_parse_cli(["yinz", "terminal", flag]).unwrap_err();
        assert_eq!(help.kind(), ErrorKind::DisplayHelp);
        assert_eq!(help.to_string(), expected.to_string());
    }
    let parse_mode =
        |name| try_parse_cli(["yinz", "terminal", name, "--startup-mode", "mistake"]).unwrap_err();
    let error = parse_mode("options");
    assert_eq!(error.kind(), ErrorKind::ValueValidation);
    assert_eq!(error.to_string(), parse_mode("demo").to_string());

    let child =
        try_parse_cli(["yinz", "terminal", "options", "--pane-frames", "mistake"]).unwrap_err();
    assert!(child.to_string().contains("mistake"));
    let mixed = try_parse_cli([
        "yinz",
        "terminal",
        "options",
        "--pane-frames",
        "false",
        "--create",
    ])
    .unwrap_err();
    assert!(mixed.to_string().contains("unexpected argument '--create'"));
    assert!(mixed.to_string().contains("put --create before options"));
    assert!(!mixed.to_string().contains("--remote"));
    let unknown = try_parse_cli(["yinz", "terminal", "options", "--create", "--typo"]).unwrap_err();
    assert!(unknown.to_string().contains("unexpected argument '--typo'"));
    let named =
        try_parse_cli(["yinz", "terminal", "demo", "options", "--create", "--help"]).unwrap_err();
    assert_eq!(named.kind(), ErrorKind::UnknownArgument);
    assert!(named.to_string().contains(TERMINAL_CREATE_EXAMPLE));
    assert!(!named.to_string().contains("--remote"));
    let attach = try_parse_cli(["yinz", "attach", "terminal", "options", "--create"]).unwrap_err();
    assert!(!attach.to_string().contains(TERMINAL_CREATE_EXAMPLE));
}

#[test]
fn native_session_options_misplaced_flags_keep_their_meaning() {
    for (flag, value, hint, misleading) in [
        (
            "--layout",
            "compact",
            "move --layout and its value before `terminal`",
            "--layout-dir",
        ),
        (
            "--startup-mode",
            "maximized",
            "move --startup-mode and its value before `options`",
            "--default-mode",
        ),
    ] {
        let error = try_parse_cli([
            "yinz",
            "terminal",
            "--create",
            "demo",
            "options",
            "--pane-frames",
            "false",
            flag,
            value,
        ])
        .unwrap_err();
        assert_eq!(error.kind(), clap::error::ErrorKind::UnknownArgument);
        let text = error.to_string();
        assert!(text.contains(hint) && !text.contains(misleading), "{text}");
    }
    let cli = try_parse_cli([
        "yinz",
        "--layout",
        "compact",
        "terminal",
        "--create",
        "demo",
        "--startup-mode",
        "maximized",
        "options",
        "--pane-frames",
        "false",
    ])
    .unwrap();
    assert_eq!(cli.layout.as_deref(), Some(std::path::Path::new("compact")));
    let Some(Command::Terminal(args)) = cli.command else {
        panic!("expected terminal")
    };
    assert_eq!(
        args.startup_mode,
        Some(yinz_types::input::native_terminal::StartupMode::Maximized)
    );
    assert_eq!(args.session_options().unwrap().pane_frames, Some(false));
}

#[test]
fn native_session_options_misplaced_session_selector() {
    use clap::error::ErrorKind;

    let argv = [
        "yinz",
        "terminal",
        "--create",
        "options",
        "--pane-frames",
        "false",
        "--session",
        "production",
    ];
    let error = try_parse_cli(argv).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::UnknownArgument);
    let text = error.to_string();
    assert!(
        text.contains("move --session and its value before `terminal` in your original command"),
        "{text}"
    );
    assert!(!text.contains("--session-name"), "{text}");

    let literal = try_parse_cli([
        "yinz",
        "terminal",
        "--create",
        "options",
        "--session",
        "production",
    ])
    .unwrap_err()
    .to_string();
    assert!(
        literal.contains("remove the lone `options` session name"),
        "{literal}"
    );

    for selector in ["-s", "--session"] {
        let error = try_parse_cli([
            "yinz",
            "terminal",
            "--headless",
            "old",
            "options",
            selector,
            "production",
        ])
        .unwrap_err();
        assert_eq!(error.kind(), ErrorKind::UnknownArgument);
        let text = error.to_string();
        assert!(
            text.contains("move the session selector and its value before `terminal`"),
            "{text}"
        );
        assert!(
            text.contains(
                "remove both the positional session name and the empty `options` command"
            ),
            "{text}"
        );
    }

    let remote = try_parse_cli(argv.into_iter().chain(["--remote=box"]))
        .unwrap_err()
        .to_string();
    assert!(
        remote.contains("configure the session on the remote host"),
        "{remote}"
    );
    assert!(!remote.contains("--session-name"), "{remote}");
}

#[test]
fn native_session_options_misplaced_create_index_retries_keep_overrides() {
    let mut argv = vec![
        "yinz",
        "terminal",
        "--index",
        "0",
        "options",
        "--pane-frames",
        "false",
        "--create",
    ];
    let error = try_parse_cli(argv.iter().copied()).unwrap_err().to_string();
    assert!(error.contains("first remove the trailing --create, keeping your session options. Retry to attach by index"), "{error}");
    assert!(
        error.contains("also replace --index and its value with --create NAME"),
        "{error}"
    );

    assert_eq!(argv.pop(), Some("--create"));
    let Some(Command::Terminal(attach)) = try_parse_cli(argv.iter().copied()).unwrap().command
    else {
        panic!("expected terminal")
    };
    assert_eq!(attach.index, Some(0));
    assert!(!attach.create);
    assert_eq!(attach.session_options().unwrap().pane_frames, Some(false));

    argv[2..4].copy_from_slice(&["--create", "demo"]);
    let Some(Command::Terminal(create)) = try_parse_cli(argv).unwrap().command else {
        panic!("expected terminal")
    };
    assert!(create.create);
    assert_eq!(create.index, None);
    assert_eq!(create.session_name.as_deref(), Some("demo"));
    assert_eq!(create.session_options(), attach.session_options());
}

#[test]
fn native_session_options_misplaced_create_respects_destination() {
    for prefix in [
        &["terminal", "--remote", "box", "demo"][..],
        &["--remote=box", "terminal", "demo"],
    ] {
        let error = try_parse_cli(["yinz"].into_iter().chain(prefix.iter().copied()).chain([
            "options",
            "--pane-frames",
            "false",
            "--create",
        ]))
        .unwrap_err();
        let text = error.to_string();
        assert!(
            text.contains("configure the session on the remote host"),
            "{text}"
        );
        assert!(!text.contains(TERMINAL_CREATE_EXAMPLE), "{text}");
    }
    let trailing_remote = try_parse_cli([
        "yinz",
        "terminal",
        "demo",
        "options",
        "--pane-frames",
        "false",
        "--create",
        "--remote=box",
    ])
    .unwrap_err()
    .to_string();
    assert!(
        trailing_remote.contains("configure the session on the remote host"),
        "{trailing_remote}"
    );
}

#[test]
fn native_session_options_parse_explicit_overrides_and_selectors() {
    for (prefix, session, name, index, create) in [
        (
            &["terminal", "--create", "demo"][..],
            None,
            Some("demo"),
            None,
            true,
        ),
        (
            &["--session=options", "terminal", "--create"],
            Some("options"),
            None,
            None,
            true,
        ),
        (&["terminal", "--index", "0"], None, None, Some(0), false),
        (&["terminal"], None, None, None, false),
        (
            &["terminal", "--working-directory", "options"],
            None,
            None,
            None,
            false,
        ),
    ] {
        let cli = try_parse_cli(["yinz"].into_iter().chain(prefix.iter().copied()).chain([
            "options",
            "--pane-frames",
            "false",
        ]))
        .unwrap();
        assert_eq!(cli.session.as_deref(), session);
        let Some(Command::Terminal(args)) = cli.command else {
            panic!("expected terminal")
        };
        assert_eq!(args.session_name.as_deref(), name);
        assert_eq!((args.index, args.create), (index, create));
        let options = args.session_options().unwrap();
        assert_eq!(options.pane_frames, Some(false));
        assert_eq!(options.mouse_mode, None);
    }
    let cli = try_parse_cli(["yinz", "terminal", "demo", "options"]).unwrap();
    let Some(Command::Terminal(args)) = cli.command else {
        panic!("expected terminal")
    };
    assert_eq!(args.session_name.as_deref(), Some("demo"));
    assert_eq!(args.session_options(), Some(&CliOptions::default()));
    for prefix in [&["yinz"][..], &["yinz", "attach", "demo"]] {
        let cli =
            try_parse_cli(
                prefix
                    .iter()
                    .copied()
                    .chain(["options", "--pane-frames", "false"]),
            )
            .unwrap();
        assert_eq!(cli.options().unwrap().pane_frames, Some(false));
    }
    for flag in ["-h", "--help"] {
        let help = try_parse_cli(["yinz", "terminal", "demo", "options", flag]).unwrap_err();
        assert_eq!(help.kind(), clap::error::ErrorKind::DisplayHelp);
        let text = help.to_string();
        assert!(text.contains("[SESSION_NAME] options"), "{text}");
        assert!(
            text.contains("positional SESSION_NAME or the root --session"),
            "{text}"
        );
        assert!(text.contains(TERMINAL_CREATE_EXAMPLE), "{text}");
        assert!(
            text.contains("Set session_name in the session configuration"),
            "{text}"
        );
        assert!(
            text.contains("Set attach_to_session in the session configuration"),
            "{text}"
        );
    }
}

#[test]
fn terminal_index_parses_and_conflicts_with_other_selectors() {
    use clap::error::ErrorKind;
    let args = try_parse_cli(["yinz", "terminal", "--index", "0", "--headless"]).unwrap();
    let Some(Command::Terminal(args)) = args.command else {
        panic!("expected native terminal command");
    };
    assert_eq!(args.index, Some(0));
    for other in ["named", "--create"] {
        let error = try_parse_cli(["yinz", "terminal", "--index", "0", other]).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::ArgumentConflict);
        let error = error.to_string();
        assert_terminal_index_usage(&error);
    }
    for invalid in ["-1", "1.0", "abc", "18446744073709551616"] {
        assert!(try_parse_cli(["yinz", "terminal", &format!("--index={invalid}")]).is_err());
    }
}

#[test]
fn terminal_index_help_describes_the_local_order() {
    let help = try_parse_cli(["yinz", "terminal", "--help"])
        .unwrap_err()
        .to_string();
    assert_terminal_index_usage(&help);
    let help = help.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(
        help.contains("With neither a name nor --index, attach to the only running session"),
        "{help}"
    );
    assert!(
        help.contains("Zero-based index of a responding local session"),
        "{help}"
    );
    assert!(
        help.contains("oldest socket modification time first"),
        "{help}"
    );
}

fn assert_terminal_index_usage(text: &str) {
    let mut lines = text.lines().skip_while(|line| !line.starts_with("Usage:"));
    assert_eq!(
        lines.next(),
        Some("Usage: yinz terminal [OPTIONS] [SESSION_NAME] [options [SESSION_OPTIONS]...]"),
        "{text}"
    );
    assert_eq!(
        lines.next().map(str::trim),
        Some("yinz terminal [OPTIONS] -- SESSION_NAME"),
        "{text}"
    );
    assert_eq!(
        lines.next().map(str::trim),
        Some("yinz terminal --index <N> [OPTIONS] [options <SESSION_OPTION>...]"),
        "{text}"
    );
}

#[test]
fn ansi_attach_index_help_describes_the_local_order() {
    let help = try_parse_cli(["yinz", "attach", "--help"])
        .unwrap_err()
        .to_string();
    let help = help.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(
        help.contains("Zero-based index of a responding local session"),
        "{help}"
    );
    assert!(
        help.contains("oldest socket modification time first"),
        "{help}"
    );
}

#[test]
fn list_sessions_order_help_describes_default_and_reverse() {
    let help = try_parse_cli(["yinz", "list-sessions", "--help"])
        .unwrap_err()
        .to_string();
    assert!(
        help.contains("responding sessions first, oldest socket modification time first"),
        "{help}"
    );
    assert!(
        help.contains("Reverse the display order without changing attachment indices"),
        "{help}"
    );
}

#[test]
fn native_startup_dimensions_flags() {
    let omitted = try_parse_cli(["yinz", "terminal"]).unwrap();
    let explicit = try_parse_cli(["yinz", "terminal", "--cols", "120", "--rows", "40"]).unwrap();
    let (Some(Command::Terminal(omitted)), Some(Command::Terminal(explicit))) =
        (omitted.command, explicit.command)
    else {
        panic!("expected native terminal commands");
    };
    assert_eq!((omitted.cols, omitted.rows), (None, None));
    assert_eq!((explicit.cols, explicit.rows), (Some(120), Some(40)));
    assert_eq!(omitted.opening_size(), explicit.opening_size());
    let extremes = try_parse_cli([
        "yinz",
        "terminal",
        "--cols",
        "1",
        "--rows",
        "4096",
        "--startup-mode",
        "remember",
    ])
    .unwrap();
    let Some(Command::Terminal(extremes)) = extremes.command else {
        panic!("expected native terminal command");
    };
    assert_eq!((extremes.cols, extremes.rows), (Some(1), Some(4096)));
    assert_eq!(
        extremes.startup_mode,
        Some(yinz_types::input::native_terminal::StartupMode::Remember)
    );
    assert_eq!(omitted.startup_mode, None);
    for flag in ["--cols", "--rows"] {
        for value in ["0", "4097", "2.0"] {
            assert!(try_parse_cli(["yinz", "terminal", flag, value]).is_err());
        }
    }
}
#[test]
fn warp_tab_uses_tab_id() {
    use yinz_types::input::actions::Action;

    for (direction, expected) in [
        (
            "--to-session",
            Action::WarpTab {
                tab_id: Some(TabId::new(7)),
                to_session: "work".into(),
            },
        ),
        (
            "--from-session",
            Action::WarpTabFrom {
                tab_id: TabId::new(7),
                from_session: "work".into(),
            },
        ),
    ] {
        let parsed = try_parse_cli([
            "yinz", "action", "warp-tab", direction, "work", "--tab-id", "7",
        ])
        .unwrap();
        let Some(Command::Action(action)) = parsed.command else {
            panic!("expected an action");
        };
        assert_eq!(
            crate::actions::actions_from_cli(
                *action,
                PathResolution::Local(Box::new(PathBuf::new)),
                None
            )
            .unwrap(),
            vec![expected],
        );
        assert!(try_parse_cli([
            "yinz",
            "action",
            "warp-tab",
            direction,
            "work",
            "--tab-index",
            "7",
        ])
        .is_err());
    }
    assert_eq!(
        crate::actions::actions_from_cli(
            CliAction::WarpTab {
                tab_id: None,
                to_session: None,
                from_session: Some("work".into()),
            },
            PathResolution::Local(Box::new(PathBuf::new)),
            None
        )
        .unwrap_err(),
        "--from-session also needs --tab-id",
    );
}

#[test]
fn removed_automation_spellings_have_no_aliases() {
    for args in [
        vec!["yinz", "action", "arrange-panes-by-project"],
        vec!["yinz", "action", "agent-list"],
        vec!["yinz", "action", "agent-wait", "terminal_7", "idle"],
        vec!["yinz", "action", "agent-runs"],
        vec!["yinz", "agents", "skills", "install"],
    ] {
        assert!(try_parse_cli(args).is_err());
    }
}

#[test]
fn native_terminal_help_shows_remote_attach_and_create() {
    for flag in ["-h", "--help"] {
        let help = try_parse_cli(["yinz", "terminal", flag]).unwrap_err();
        assert_eq!(help.kind(), clap::error::ErrorKind::DisplayHelp);
        let help = help.to_string();
        assert!(help.contains("--remote <HOST>"), "{help}");
        assert!(help.contains("yinz terminal --remote HOST NAME "), "{help}");
        assert!(
            help.contains("yinz terminal --remote HOST NAME --create"),
            "{help}"
        );
        assert!(help.contains("local or on the --remote host"), "{help}");
        assert!(
            !help.contains("Native windows open local sessions"),
            "{help}"
        );
        // The global --remote text describes `yinz --remote`, which this command contradicts.
        // The local examples below the flag descriptions can use the root --session selector.
        let (flags, examples) = help.split_once("Examples:").unwrap();
        assert!(examples
            .contains("yinz --session=options terminal --create options --pane-frames false"));
        let words = flags.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(
            words.contains("Open the window on a session on this SSH host or ssh_config alias"),
            "{help}"
        );
        assert!(
            words.contains("choose among several, or create one if empty"),
            "{help}"
        );
        for global in ["Without a subcommand", "--session", "start a new session"] {
            assert!(!words.contains(global), "{global}: {help}");
        }
    }
    // Other commands keep the global --remote text.
    let help = try_parse_cli(["yinz", "attach", "--help"])
        .unwrap_err()
        .to_string();
    let words = help.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(words.contains("Without a subcommand"), "{help}");
    // --remote is global, so it parses before and after `terminal`.
    for (args, session, create) in [
        (
            vec!["yinz", "terminal", "--remote", "box", "demo"],
            Some("demo"),
            false,
        ),
        (
            vec!["yinz", "--remote", "box", "terminal", "demo"],
            Some("demo"),
            false,
        ),
        (
            vec!["yinz", "terminal", "--remote", "box", "demo", "--create"],
            Some("demo"),
            true,
        ),
        (
            vec!["yinz", "--remote", "box", "terminal", "--create", "demo"],
            Some("demo"),
            true,
        ),
        (
            vec!["yinz", "terminal", "--remote", "user@box"],
            None,
            false,
        ),
        (vec!["yinz", "--remote", "box", "terminal"], None, false),
    ] {
        let parsed = try_parse_cli(args.clone()).unwrap();
        assert!(
            matches!(parsed.remote.as_deref(), Some("box" | "user@box")),
            "{args:?}"
        );
        let Some(Command::Terminal(terminal)) = parsed.command else {
            panic!("{args:?} did not parse as terminal");
        };
        assert_eq!(terminal.session_name.as_deref(), session, "{args:?}");
        assert_eq!(terminal.create, create, "{args:?}");
    }
}

#[test]
fn native_terminal_remote_takes_a_dash_leading_session_after_double_dash() {
    // The lost-connection window prints `yinz terminal --remote HOST -- NAME`.
    let parsed = try_parse_cli(["yinz", "terminal", "--remote", "box", "--", "-dev"]).unwrap();
    assert_eq!(parsed.remote.as_deref(), Some("box"));
    let Some(Command::Terminal(terminal)) = parsed.command else {
        panic!("did not parse as terminal");
    };
    assert_eq!(terminal.session_name.as_deref(), Some("-dev"));
    assert!(try_parse_cli(["yinz", "terminal", "--remote", "box", "-dev"]).is_err());
}

#[test]
fn plugin_launch_help_explains_early_build_acknowledgement() {
    for args in [
        vec!["yinz", "plugin", "--help"],
        vec!["yinz", "action", "launch-plugin", "--help"],
        vec!["yinz", "action", "launch-or-focus-plugin", "--help"],
    ] {
        let help = try_parse_cli(&args).unwrap_err();
        assert_eq!(help.kind(), clap::error::ErrorKind::DisplayHelp);
        let text = help
            .to_string()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        for phrase in [
            r#"An ordinary open prints a "runs headless" line before the ID if the plugin is already known to be headless."#,
            "A queued manifest build can return only the ID before compilation finishes. No headless notice follows.",
            "Check yinz plugins list --running --json for the eventual pane and latest_error fields.",
        ] {
            assert!(text.contains(phrase), "{args:?} missing {phrase} in {text}");
        }
    }
}

#[test]
fn skip_plugin_cache_help_and_parsing() {
    for mut args in [
        vec!["yinz", "plugin"],
        vec!["yinz", "action", "new-pane"],
        vec!["yinz", "action", "launch-plugin"],
        vec!["yinz", "action", "launch-or-focus-plugin"],
        vec!["yinz", "action", "pipe"],
    ] {
        args.push("--help");
        let help = try_parse_cli(&args).unwrap_err();
        assert_eq!(help.kind(), clap::error::ErrorKind::DisplayHelp);
        let text = help
            .to_string()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        assert!(text.contains("--skip-plugin-cache Compatibility no-op. Rebuild and restage external plugins or use the manifest build command. Rebuild Yinz for builtins."), "{text}");
        args.pop();
        let command = *args.last().unwrap();
        args.push("--skip-plugin-cache");
        match command {
            "plugin" => args.push("--"),
            "new-pane" | "pipe" => args.push("--plugin"),
            _ => {},
        }
        args.push("yinz:strider");
        try_parse_cli(args).unwrap();
    }
}

#[test]
fn repl_is_not_a_command() {
    for args in [
        &["yinz", "repl"][..],
        &["yinz", "repl", "--eval", "1"],
        &["yinz", "--remote", "host", "repl"],
    ] {
        let error = try_parse_cli(args).unwrap_err();
        assert_eq!(
            error.kind(),
            clap::error::ErrorKind::InvalidSubcommand,
            "{args:?}: {error}"
        );
    }
    let help = try_parse_cli(["yinz", "--help"]).unwrap_err().to_string();
    assert!(!help.to_lowercase().contains("repl "), "{help}");
}

#[test]
fn yinz_open_passes_everything_after_the_app_to_it() {
    for args in [
        &["gedit"][..],
        &["gedit", "--help", "--remote", "host", "-d"],
        &["sh", "-c", "exit 7"],
        &["app", "--", "--flag", "--"],
    ] {
        let parsed = try_parse_cli([&["yinz", "--debug", "open"], args].concat()).unwrap();
        assert!(parsed.debug && parsed.remote.is_none());
        let Some(Command::Open { command }) = parsed.command else {
            panic!("{args:?} is not an app to open");
        };
        assert_eq!(command, args);
    }
}

#[test]
fn yinz_open_needs_an_app() {
    use clap::error::ErrorKind;
    for (args, expected) in [
        (&["yinz", "open"][..], ErrorKind::MissingRequiredArgument),
        (&["yinz", "open", "--bogus"], ErrorKind::UnknownArgument),
        (&["yinz", "open", "--help"], ErrorKind::DisplayHelp),
    ] {
        let error = try_parse_cli(args).unwrap_err();
        assert_eq!(error.kind(), expected, "{args:?}: {error}");
        assert!(error.to_string().contains("yinz open <COMMAND> [ARGS]..."));
    }
}

#[test]
fn help_preserves_the_existing_cli() {
    for (args, expected) in [
        (
            vec!["yinz", "--help"],
            include_str!("../test-fixtures/help-root.txt"),
        ),
        (
            vec!["yinz", "options", "--help"],
            include_str!("../test-fixtures/help-options.txt"),
        ),
        (
            vec!["yinz", "action", "--help"],
            include_str!("../test-fixtures/help-action.txt"),
        ),
    ] {
        let help = try_parse_cli(args).unwrap_err();
        assert_eq!(help.kind(), clap::error::ErrorKind::DisplayHelp);
        // Clap can pad blank lines with spaces. Compare the visible help text.
        assert_eq!(
            help.to_string()
                .lines()
                .map(str::trim_end)
                .collect::<Vec<_>>(),
            expected.lines().map(str::trim_end).collect::<Vec<_>>()
        );
    }
}

use super::*;
use hegel::generators;

#[test]
fn legacy_hocus_launchers_remain_compatible_with_running_servers() {
    for launcher in ["codex", "muse"] {
        let parsed = try_parse_cli([
            "yinz",
            "hocus",
            launcher,
            "--command",
            launcher,
            "--",
            "--help",
        ])
        .unwrap();
        match parsed.command {
            Some(Command::Agent(
                Agent::Codex { command, args } | Agent::Muse { command, args },
            )) => {
                assert_eq!(command, std::path::PathBuf::from(launcher));
                assert_eq!(args, ["--help"]);
            },
            other => panic!("expected agent launcher, got {other:?}"),
        }
    }
}

pub(crate) fn try_parse_cli<I, S>(args: I) -> Result<CliArgs, clap::Error>
where
    I: IntoIterator<Item = S>,
    S: Into<OsString>,
{
    let args: Vec<OsString> = args.into_iter().map(Into::into).collect();
    crate::with_cli_stack(move || CliArgs::try_parse_invocation(args))
}

#[test]
fn max_panes_must_be_positive_when_provided() {
    let error = try_parse_cli(["yinz", "--max-panes", "0"]).unwrap_err();
    assert_eq!(error.kind(), clap::error::ErrorKind::ValueValidation);
    for limit in [1, 12, usize::MAX] {
        let cli = try_parse_cli(["yinz", "--max-panes", &limit.to_string()]).unwrap();
        assert_eq!(cli.max_panes, Some(limit));
    }
    assert_eq!(try_parse_cli(["yinz"]).unwrap().max_panes, None);
}

#[test]
fn remote_bootstrap_accepts_startup_state_and_defaults_to_omitted_flags() {
    for explicit in [false, true] {
        let mut args = vec!["yinz"];
        if explicit {
            args.extend(["--max-panes", "3", "--debug"]);
        }
        args.extend([
            "remote-session",
            "--create",
            "--client-version",
            "test",
            "--contract-version",
            "1",
        ]);
        let size = r#"{"rows":60,"cols":120}"#;
        if explicit {
            args.extend(["--terminal-window-size", size, "--bootstrap-version", "1"]);
        }
        args.extend(["--", "saved session"]);
        let cli = try_parse_cli(args).unwrap();
        assert_eq!(cli.max_panes, explicit.then_some(3));
        assert_eq!(cli.debug, explicit);
        let Some(Command::RemoteSession {
            terminal_window_size,
            bootstrap_version,
            session_name,
            ..
        }) = cli.command
        else {
            panic!("expected remote session bootstrap");
        };
        assert_eq!(terminal_window_size.as_deref(), explicit.then_some(size));
        // Older clients omit it; 0 then fails the version check with a mismatch error.
        assert_eq!(bootstrap_version, usize::from(explicit));
        assert_eq!(session_name.as_deref(), Some("saved session"));
    }
}

#[test]
fn remote_bootstrap_names_are_optional_only_for_new_sessions() {
    let parse = |extra: &[&str]| {
        let mut args = vec![
            "yinz",
            "remote-session",
            "--client-version",
            "test",
            "--contract-version",
            "1",
        ];
        args.extend(extra);
        try_parse_cli(args)
    };
    for (extra, expected) in [
        (&["--new"][..], (true, None)),
        (&["--new", "--", "work"][..], (true, Some("work"))),
        (&["--create", "--", "work"][..], (false, Some("work"))),
    ] {
        let Some(Command::RemoteSession {
            new, session_name, ..
        }) = parse(extra).unwrap().command
        else {
            panic!("expected remote session bootstrap");
        };
        assert_eq!((new, session_name.as_deref()), expected);
    }
    for extra in [
        &[][..],
        &["--create"][..],
        &["--new", "--create", "--", "work"][..],
    ] {
        assert!(parse(extra).is_err(), "{extra:?}");
    }
}

#[test]
fn remote_relay_requires_every_version_the_fingerprint_and_a_name() {
    let complete = [
        "yinz",
        "remote-relay",
        "--client-version",
        "test",
        "--contract-version",
        "1",
        "--bootstrap-version",
        "3",
        "--client-fingerprint",
        "not checked here",
        "--",
        "saved session",
    ];
    let Some(Command::RemoteRelay {
        client_version,
        contract_version,
        bootstrap_version,
        client_fingerprint,
        keep_alive_ms,
        detached,
        session_name,
    }) = try_parse_cli(complete).unwrap().command
    else {
        panic!("expected the remote relay");
    };
    assert_eq!(client_version, "test");
    assert_eq!((contract_version, bootstrap_version), (1, 3));
    assert_eq!(client_fingerprint, "not checked here");
    assert_eq!(keep_alive_ms.millis(), 500);
    for interval in ["499", "500", "5000", "30000", "30001", "bad"] {
        let mut args = complete.to_vec();
        args.splice(10..10, ["--keep-alive-ms", interval]);
        let parsed = try_parse_cli(&args);
        if matches!(interval, "500" | "5000" | "30000") {
            assert!(
                matches!(parsed.unwrap().command, Some(Command::RemoteRelay { keep_alive_ms, .. }) if keep_alive_ms.millis().to_string() == interval)
            );
        } else {
            assert!(parsed.unwrap_err().to_string().contains("500 to 30000"));
        }
    }
    assert!(!detached);
    assert_eq!(session_name, "saved session");

    for option in (2..10).step_by(2) {
        let mut args = complete.to_vec();
        args.drain(option..option + 2);
        assert!(try_parse_cli(&args).is_err(), "{args:?}");
    }
    assert!(try_parse_cli(&complete[..10]).is_err());
}

#[test]
fn a_remote_tunnel_takes_a_numeric_relay_address_a_fingerprint_and_a_socket() {
    let parse = |relay: &str| {
        try_parse_cli([
            "yinz",
            "remote-tunnel",
            "--relay",
            relay,
            "--relay-fingerprint",
            "abcd",
            "--socket",
            "/run/tunnel.sock",
        ])
    };
    for address in ["192.0.2.1:4433", "[2001:db8::1]:4433"] {
        let Some(Command::RemoteTunnel {
            relay,
            relay_fingerprint,
            keep_alive_ms,
            socket,
        }) = parse(address).unwrap().command
        else {
            panic!("expected a remote tunnel");
        };
        assert_eq!(relay.to_string(), address);
        assert_eq!(relay_fingerprint, "abcd");
        assert_eq!(keep_alive_ms.millis(), 500);
        assert_eq!(socket, std::path::Path::new("/run/tunnel.sock"));
    }
    for address in ["example.com:4433", "192.0.2.1", "2001:db8::1"] {
        assert!(parse(address).is_err(), "{address}");
    }
    let missing = ["--relay", "--relay-fingerprint", "--socket"];
    let error = try_parse_cli(["yinz", "remote-tunnel"]).unwrap_err();
    for flag in missing {
        assert!(error.to_string().contains(flag), "{error}");
    }
}

#[test]
fn removed_startup_tips_flag_is_unknown() {
    let error = try_parse_cli(["yinz", "options", "--show-startup-tips", "true"]).unwrap_err();
    assert_eq!(error.kind(), clap::error::ErrorKind::UnknownArgument);
}

#[test]
fn a_plugin_launch_takes_the_url_and_nothing_else_by_default() {
    let cli = try_parse_cli(["yinz", "action", "launch-or-focus-plugin", "agents"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(Command::Action(action))
            if matches!(*action, CliAction::LaunchOrFocusPlugin {
                floating: false,
                in_place: false,
                move_to_focused_tab: false,
                ..
            })
    ));
}

#[test]
fn list_sessions_exited_flag_is_opt_in() {
    let default = try_parse_cli(["yinz", "list-sessions"]).unwrap();
    assert!(matches!(
        default.command,
        Some(Command::Sessions(Sessions::ListSessions {
            exited: false,
            ..
        }))
    ));

    let exited = try_parse_cli(["yinz", "list-sessions", "--exited"]).unwrap();
    assert!(matches!(
        exited.command,
        Some(Command::Sessions(Sessions::ListSessions {
            exited: true,
            ..
        }))
    ));
}

/// Every field of a `yinz subscribe` invocation survives the argv round-trip, with
/// the documented convention that a bare `--scrollback` (all scrollback) is `Some(0)`.
#[hegel::test]
fn subscribe_argv_roundtrips(tc: hegel::TestCase) {
    let pane_ids: Vec<String> = tc
        .draw(
            generators::vecs(generators::sampled_from(vec![
                "terminal_1",
                "terminal_42",
                "plugin_2",
                "3",
            ]))
            .min_size(1)
            .max_size(4),
        )
        .iter()
        .map(|s| s.to_string())
        .collect();
    // None = flag absent, Some(None) = bare flag, Some(Some(n)) = flag with a value
    let scrollback_arg = tc.draw(generators::optional(generators::optional(
        generators::integers::<usize>().max_value(10_000),
    )));
    let json = tc.draw(generators::booleans());
    let ansi = tc.draw(generators::booleans());

    let mut args = vec!["yinz".to_string(), "subscribe".to_string()];
    for id in &pane_ids {
        args.push("--pane-id".into());
        args.push(id.clone());
    }
    match scrollback_arg {
        None => {},
        Some(None) => args.push("--scrollback".into()),
        Some(Some(n)) => {
            args.push("--scrollback".into());
            args.push(n.to_string());
        },
    }
    if json {
        args.push("--format".into());
        args.push("json".into());
    }
    if ansi {
        args.push("--ansi".into());
    }

    let parsed =
        try_parse_cli(args.clone()).unwrap_or_else(|e| panic!("failed to parse {:?}: {}", args, e));
    let s = match parsed.command {
        Some(Command::Subscribe(s)) => s,
        other => panic!("expected Subscribe from {:?}, got {:?}", args, other),
    };

    assert_eq!(s.pane_id, pane_ids, "args: {:?}", args);
    assert_eq!(
        s.scrollback,
        match scrollback_arg {
            None => None,
            Some(None) => Some(0),
            Some(Some(n)) => Some(n),
        },
        "args: {:?}",
        args
    );
    assert_eq!(
        matches!(s.format, SubscribeFormat::Json),
        json,
        "args: {:?}",
        args
    );
    assert_eq!(s.ansi, ansi, "args: {:?}", args);
}

#[test]
fn subscribe_requires_pane_id() {
    let result = try_parse_cli(["yinz", "subscribe"]);
    assert!(result.is_err());
}

#[test]
fn legacy_scheme_commands_are_removed() {
    for command in ["write", "edit", "format", "test"] {
        assert!(try_parse_cli(["yinz", "plugins", command, "keys"]).is_err());
    }
    assert!(try_parse_cli(["yinz", "plugins", "check"]).is_ok());
    assert!(try_parse_cli(["yinz", "plugins", "log", "keys", "-l", "5"]).is_ok());
    assert!(try_parse_cli(["yinz", "plugins", "dir"]).is_ok());
    assert!(try_parse_cli(["yinz", "plugins", "write"]).is_err());
}

#[test]
fn lifecycle_events_and_watch_share_filters() {
    let watch = try_parse_cli([
        "yinz",
        "agent",
        "watch",
        "--pane",
        "terminal_7",
        "--kind",
        "codex",
        "--kind",
        "claude",
        "--project",
        "yinz",
        "--lifecycle-type",
        "turn_completed",
        "--cursor",
        "saved",
        "--json",
    ])
    .unwrap();
    let Some(Command::Agent(Agent::Watch { filters, json })) = watch.command else {
        panic!("expected watch");
    };
    assert!(json);
    assert_eq!(filters.pane[0].to_string(), "terminal_7");
    assert_eq!(filters.kind, ["codex", "claude"]);
    assert_eq!(filters.project, ["yinz"]);
    assert_eq!(filters.cursor.as_deref(), Some("saved"));
    let events = try_parse_cli([
        "yinz",
        "events",
        "--event-type",
        "agent_lifecycle",
        "--pane",
        "7",
    ])
    .unwrap();
    let Some(Command::Events(events)) = events.command else {
        panic!("expected events");
    };
    assert_eq!(events.event_type, ["agent_lifecycle"]);
    assert_eq!(events.filters.pane, filters.pane);
    assert!(try_parse_cli(["yinz", "agent", "watch", "--pane", "plugin_7"]).is_err());
}

#[test]
fn events_takes_any_number_of_types() {
    let parsed = try_parse_cli(["yinz", "events"]).unwrap();
    match parsed.command {
        Some(Command::Events(events)) => assert!(events.event_type.is_empty()),
        other => panic!("expected Events, got {other:?}"),
    }
    let parsed = try_parse_cli([
        "yinz",
        "events",
        "--type",
        "PaneUpdate",
        "cwd_changed",
        "-t",
        "TabUpdate",
    ])
    .unwrap();
    match parsed.command {
        Some(Command::Events(events)) => assert_eq!(
            events.event_type,
            vec!["PaneUpdate", "cwd_changed", "TabUpdate"]
        ),
        other => panic!("expected Events, got {other:?}"),
    }
}

/// Both spellings name an event, and only a streamable one: a keystroke is one client's
/// input, not session state, however it is spelled.
#[test]
fn event_types_are_named_in_either_spelling_and_only_if_streamable() {
    use yinz_types::data::EventType;
    assert_eq!(
        EventType::from_cli_name("PaneUpdate"),
        Some(EventType::PaneUpdate)
    );
    assert_eq!(
        EventType::from_cli_name("pane_update"),
        Some(EventType::PaneUpdate)
    );
    assert_eq!(
        EventType::from_cli_name(" file_system_create "),
        Some(EventType::FileSystemCreate)
    );
    assert_eq!(EventType::from_cli_name("Key"), None);
    assert_eq!(EventType::from_cli_name("key"), None);
    assert_eq!(EventType::from_cli_name("NotAnEvent"), None);
    for name in EventType::cli_streamable_names() {
        assert!(EventType::from_cli_name(&name).is_some(), "{name}");
    }
}
#[test]
fn neutral_agent_cli_keeps_hooks_separate_from_launchers() {
    for action in ["install", "status", "uninstall"] {
        let help = try_parse_cli(["yinz", "hooks", action, "--help"])
            .unwrap_err()
            .to_string();
        let help = help.split_whitespace().collect::<Vec<_>>().join(" ");
        for phrase in [
            "AGENT_OR_PLUGIN",
            "default (all) covers only built-in hook targets",
            "same source path to install, status and uninstall",
            "plugin.kdl or plugin directory",
        ] {
            assert!(help.contains(phrase), "{help}");
        }
        assert!(try_parse_cli(["yinz", "hooks", action, "--agent", "./plugin.kdl"]).is_ok());
    }
    for args in [
        vec!["yinz", "hooks", "status"],
        vec!["yinz", "agent", "codex", "--", "--model", "local"],
        vec!["yinz", "agent", "muse-report"],
        vec!["yinz", "hocus", "codex"],
    ] {
        assert!(try_parse_cli(args).is_ok());
    }
    for args in [
        vec!["yinz", "hocus", "hooks", "status"],
        vec!["yinz", "agent", "hooks", "status"],
    ] {
        assert!(try_parse_cli(args).is_err());
    }
}

#[test]
fn set_password_modes_and_no_secret_arguments() {
    crate::with_cli_stack(|| {
        use clap::Parser;
        for mode in [
            vec![],
            vec!["--password-stdin"],
            vec!["--clear"],
            vec!["--revoke-sessions"],
        ] {
            let mut args = vec!["yinz", "set-password"];
            args.extend(mode);
            assert!(CliArgs::try_parse_from(args).is_ok());
        }
        for args in [
            vec!["--clear", "--password-stdin"],
            vec!["--clear", "--revoke-sessions"],
            vec!["--password-stdin", "--revoke-sessions"],
            vec!["secret"],
            vec!["--password", "secret"],
        ] {
            let mut argv = vec!["yinz", "set-password"];
            argv.extend(args);
            assert!(CliArgs::try_parse_from(argv).is_err());
        }
    });
}

#[test]
fn reconfigure_help_explains_saved_native_settings_and_atomic_refusal() {
    let error = try_parse_cli(["yinz", "action", "reconfigure", "--help"]).unwrap_err();
    assert_eq!(error.kind(), clap::error::ErrorKind::DisplayHelp);
    let help = error.to_string();
    let help = help.split_whitespace().collect::<Vec<_>>().join(" ");
    for guidance in [
        "initial_columns and initial_rows",
        "even when the values already match",
        "apply to new windows",
        "cell_width",
        "line_height",
        "baseline_offset",
        "underline_offset",
        "underline_thickness",
        "cursor_trail",
        "cursor_unfocused_hollow",
        "smooth_scrolling",
        "scroll_animation_duration",
        "scroll_momentum, scroll_momentum_friction",
        "bookmark_swipe, bookmark_swipe_duration",
        "button_depth, button_pressed_depth, button_edge",
        "button_font, title_font (and their _weight, _italic and _size)",
        "ligatures/font_ligatures",
        "font_features",
        "padding_balance, padding_color, notch_mode, notch_width, notch_height, tall_tabs",
        "minimum_contrast, opacity, opacity_mode, blur, background_image or remote_background_images",
        "requires --write",
        "saved configuration/drop-in",
        "entire fragment",
        "including sibling settings",
        "Omissions and equivalent values remain valid runtime requests",
        "session's effective saved files",
        "when file reload succeeds and the edited layer wins",
        "Writes the session's managed drop-in",
        "write failures are errors",
    ] {
        assert!(help.contains(guidance), "missing {guidance}: {help}");
    }
}

#[test]
fn terminal_force_is_local_checkpoint_help_and_defaults_off_in_old_options() {
    for args in [
        vec!["yinz", "terminal", "--force-run-commands", "--", "-demo"],
        vec![
            "yinz",
            "--session",
            "demo",
            "terminal",
            "--force-run-commands",
        ],
    ] {
        let Some(Command::Terminal(terminal)) = try_parse_cli(args).unwrap().command else {
            panic!("expected terminal");
        };
        assert!(terminal.force_run_commands);
        let mut old = serde_json::to_value(&terminal).unwrap();
        old.as_object_mut().unwrap().remove("force_run_commands");
        assert!(
            !serde_json::from_value::<TerminalArgs>(old)
                .unwrap()
                .force_run_commands
        );
    }
    assert!(try_parse_cli(["yinz", "terminal", "--index", "0", "--force-run-commands"]).is_err());
    assert!(try_parse_cli(["yinz", "terminal", "--help"])
        .unwrap_err()
        .to_string()
        .contains("--force-run-commands"));
}

#[test]
#[cfg(unix)]
fn terminal_socket_name_limit_counts_bytes_under_the_selected_directory() {
    use yinz_runtime::{PathInputs, RuntimePaths};
    let mut inputs = PathInputs::for_root(std::path::Path::new("/short"));
    let paths = RuntimePaths::resolve(&inputs).unwrap();
    let limit = paths.max_session_name_bytes();
    let fits = "x".repeat(limit - 2) + "é";
    validate_session_socket(&fits, &paths).unwrap();
    let error = validate_session_socket(&(fits + "x"), &paths).unwrap_err();
    assert!(error.contains(&format!("at most {limit} bytes")), "{error}");
    inputs.socket_dir = Some(std::path::PathBuf::from(
        "x".repeat(yinz_runtime::consts::YINZ_SOCK_MAX_LENGTH),
    ));
    let paths = RuntimePaths::resolve(&inputs).unwrap();
    assert!(validate_session_socket("a", &paths)
        .unwrap_err()
        .contains("shorter YINZ_SOCKET_DIR"));
}
