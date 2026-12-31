use super::{display_command, plan, Spec};

#[test]
fn offered_provider_keeps_its_executable_options_and_prompt_template() {
    use super::OfferedProvider;
    use yinz_types::agent::provider::{with_snapshot, AgentLaunch, AgentProvider};

    let original = AgentProvider {
        kind: "custom-test".into(),
        executable: "/opt/original-agent".into(),
        aliases: vec!["custom-alias".into()],
        launch: AgentLaunch {
            args: vec!["--original".into()],
            model_args: vec!["--model={value}".into()],
            prompt_args: vec!["--prompt".into(), "{value}".into()],
            ..Default::default()
        },
        ..Default::default()
    };
    let selection = with_snapshot(std::slice::from_ref(&original), || {
        assert!(OfferedProvider::resolve("custom-alias").is_none());
        assert!(OfferedProvider::resolve("antigravity").is_none());
        OfferedProvider::resolve("custom-test").unwrap()
    });
    let spec = Spec {
        kind: Some("custom-test".into()),
        model: Some("chosen".into()),
        prompt: Some("one argument".into()),
        ..Default::default()
    };
    let replacement = AgentProvider {
        executable: "/opt/replacement-agent".into(),
        launch: AgentLaunch {
            model_args: vec!["--different-model".into(), "{value}".into()],
            prompt_args: vec!["{value}".into()],
            ..Default::default()
        },
        ..original
    };
    with_snapshot(&[replacement], || {
        let (command, _) = selection.plan(&spec).unwrap();
        assert_eq!(command.path.to_str(), Some("/opt/original-agent"));
        assert_eq!(
            command.args,
            ["--original", "--model=chosen", "--prompt", "one argument"]
        );

        let (current, _) = plan(&spec).unwrap();
        assert_eq!(current.path.to_str(), Some("/opt/replacement-agent"));
        assert_eq!(
            current.args,
            ["--different-model", "chosen", "one argument"]
        );
    });
}

#[test]
fn custom_executables_keep_their_path_and_receive_their_agent_launch_support() {
    for kind in [None, Some(" CoDeX ")] {
        let spec = Spec {
            kind: kind.map(str::to_owned),
            command: Some("/opt/tools/codex-cli".into()),
            args: vec!["--search".into()],
            effort: Some("high".into()),
            resume: Some("conversation".into()),
            ..Default::default()
        };
        assert_eq!(super::kind_for_spec(&spec).as_deref(), Some("codex"));
        let (command, _) = plan(&spec).unwrap();
        assert_eq!(command.path.to_str(), Some("yinz"));
        assert_eq!(
            &command.args[..7],
            &[
                "agent",
                "codex",
                "--command",
                "/opt/tools/codex-cli",
                "--",
                "resume",
                "conversation"
            ]
        );
        assert!(command.args.contains(&"--search".into()));
        assert!(command
            .args
            .contains(&"model_reasoning_effort=\"high\"".into()));
    }
    let (command, _) = plan(&Spec {
        command: Some("/opt/tools/claude.js".into()),
        permission_mode: Some("plan".into()),
        ..Default::default()
    })
    .unwrap();
    assert_eq!(command.path.to_str(), Some("env"));
    assert!(command.args.contains(&"/opt/tools/claude.js".into()));
    assert!(command.args.contains(&"--settings".into()));
    assert!(command.args.contains(&"--permission-mode".into()));
    assert!(command.args.contains(&"YINZ_CLAUDE_INLINE_HOOKS=1".into()));
}

#[test]
fn executable_aliases_share_argument_translation_and_validate_conflicting_kinds() {
    for alias in ["cursor-agent", "CuRsOr-AgEnT"] {
        let (command, _) = plan(&Spec {
            kind: Some(alias.into()),
            permission_mode: Some("force".into()),
            resume: Some("session".into()),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(command.path.to_str(), Some("cursor-agent"));
        assert_eq!(command.args, ["--force", "--resume", "session"]);
    }

    let error = plan(&Spec {
        kind: Some("claude".into()),
        command: Some("/opt/codex".into()),
        ..Default::default()
    })
    .unwrap_err();
    assert!(error.contains("conflicts"), "{error}");
    let error = plan(&Spec {
        command: Some("node".into()),
        args: vec!["/opt/codex.js".into()],
        ..Default::default()
    })
    .unwrap_err();
    assert!(error.contains("executable shim"), "{error}");
}

#[test]
fn indirect_agent_resumes_reject_subcommands_that_would_precede_the_executable() {
    for (program, arguments, resume_arguments) in [
        ("node", vec!["/opt/cursor-agent.js"], vec!["resume"]),
        ("node", vec!["/opt/codex.js"], vec!["resume", "--last"]),
        (
            "env",
            vec!["SETTING=value", "/opt/codex"],
            vec!["resume", "--last"],
        ),
    ] {
        let spec = Spec {
            command: Some(program.into()),
            args: arguments.iter().map(|arg| (*arg).to_owned()).collect(),
            hooks: Some(false),
            resume: Some("last".into()),
            ..Default::default()
        };
        let error = plan(&spec).unwrap_err();
        assert!(error.contains("directly executable agent shim"), "{error}");
        assert!(
            error.contains("complete resume invocation in args"),
            "{error}"
        );

        // Callers can supply an exact invocation without Yinz moving the wrapper prefix.
        let mut exact = Spec {
            resume: None,
            ..spec
        };
        exact
            .args
            .extend(resume_arguments.into_iter().map(str::to_owned));
        let (command, _) = plan(&exact).unwrap();
        if arguments.iter().any(|arg| arg.contains("codex")) {
            assert_eq!(command.path.to_str(), Some("yinz"));
            assert_eq!(
                &command.args[..5],
                ["agent", "codex-untracked", "--command", program, "--"]
            );
            assert_eq!(&command.args[5..], exact.args);
        } else {
            assert_eq!(command.path.to_str(), Some(program));
            assert_eq!(command.args, exact.args);
        }
    }
}

#[test]
fn managed_codex_resumes_reject_permission_overrides() {
    for mode in super::CODEX_PERMISSION_MODES {
        for resume in ["conversation-id", "last"] {
            for hooks in [None, Some(true), Some(false)] {
                let spec = Spec {
                    kind: Some(" CoDeX ".into()),
                    permission_mode: Some(format!(" {mode} ")),
                    resume: Some(format!(" {resume} ")),
                    hooks,
                    ..Default::default()
                };
                if hooks == Some(false) {
                    let (command, _) = plan(&spec).unwrap();
                    assert_eq!(command.path.to_str(), Some("yinz"));
                    assert_eq!(command.args[5], "resume");
                } else {
                    let error = plan(&spec).unwrap_err();
                    assert!(error.contains("omit --permission-mode"), "{error}");
                    assert!(error.contains("start a new conversation"), "{error}");
                }
                for blank in [None, Some(" \t".into())] {
                    assert!(plan(&Spec {
                        resume: blank.clone(),
                        ..spec.clone()
                    })
                    .is_ok());
                    assert!(plan(&Spec {
                        permission_mode: blank,
                        ..spec.clone()
                    })
                    .is_ok());
                }
            }
        }
    }
}

#[test]
fn codex_rejects_claude_aliases_without_restricting_provider_model_ids() {
    for model in [
        "haiku",
        "sonnet",
        "opus",
        "opusplan",
        "sonnet[1m]",
        " OPUS ",
    ] {
        let spec = Spec {
            kind: Some(" CoDeX ".into()),
            model: Some(model.into()),
            ..Default::default()
        };
        let error = plan(&spec).unwrap_err();
        assert!(error.contains(model.trim()), "{error}");
        assert!(error.contains("--kind claude"), "{error}");
        assert!(error.contains("Codex model ID"), "{error}");
        assert!(plan(&Spec {
            kind: Some("claude".into()),
            ..spec
        })
        .is_ok());
    }
    for model in [
        "gpt-6-luna",
        "future-model",
        "claude-sonnet-4",
        "provider/haiku",
        "my-local-model",
    ] {
        let (command, _) = plan(&Spec {
            kind: Some("codex".into()),
            model: Some(model.into()),
            hooks: Some(false),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(
            command.args,
            [
                "agent",
                "codex-untracked",
                "--command",
                "codex",
                "--",
                "--model",
                model
            ]
        );
    }
}

#[test]
fn display_command_drops_only_the_planners_hook_wiring() {
    let (command, _) = plan(&Spec {
        kind: Some("claude".into()),
        model: Some("haiku".into()),
        env: [("FOO".into(), "bar".into())].into(),
        ..Default::default()
    })
    .unwrap();
    let raw = shown(command);
    assert!(raw.len() > 1000, "{raw}");
    assert_eq!(display_command(&raw), "env FOO=bar claude --model haiku");

    let (command, _) = plan(&Spec {
        kind: Some("claude".into()),
        model: Some("haiku".into()),
        ..Default::default()
    })
    .unwrap();
    let raw = shown(command);
    assert_eq!(display_command(&raw), "claude --model haiku");

    // The same settings with their keys in another order, as a plugin may print them.
    let mut reordered = String::from("{\"hooks\":{");
    let settings = crate::claude_hook_settings(crate::CLAUDE_HOOK_REPORT_COMMAND);
    let events = settings["hooks"].as_object().unwrap();
    let mut names: Vec<&String> = events.keys().collect();
    names.reverse();
    for (index, name) in names.into_iter().enumerate() {
        if index > 0 {
            reordered.push(',');
        }
        reordered.push_str(&format!("{}:{}", serde_json::json!(name), events[name]));
    }
    reordered.push_str("}}");
    assert_eq!(
        display_command(&format!(
            "env {}=1 claude --model haiku --settings {reordered} --resume x",
            yinz_types::agent::AGENT_PANE_ENV
        )),
        "claude --model haiku --resume x"
    );

    for kept in [
        "echo yinz agent claude --command claude -- prompt",
        "claude --settings {\"hooks\":{}}",
        "env YINZ_CLAUDE_INLINE_HOOKS=1",
        "vim YINZ_CLAUDE_INLINE_HOOKS=1",
        "zsh",
    ] {
        assert_eq!(display_command(kept), kept);
    }
}

#[test]
fn display_args_matches_complete_claude_hook_settings_across_versions() {
    use super::{display_args, legacy_claude_hook_settings};
    use serde_json::json;

    let current = crate::claude_hook_settings(crate::CLAUDE_HOOK_REPORT_COMMAND);
    let reporting_only = legacy_claude_hook_settings();
    let mut question_only = reporting_only.clone();
    question_only["hooks"]["PermissionRequest"]
        .as_array_mut()
        .unwrap()
        .push(json!({
            "matcher": "AskUserQuestion",
            "hooks": current["hooks"]["PermissionRequest"][1]["hooks"],
        }));

    let args = |settings: &str| {
        ["--model", "haiku", "--settings", settings, "--resume", "x"].map(str::to_owned)
    };
    for settings in [
        current.to_string(),
        reporting_only.to_string(),
        question_only.to_string(),
        serde_json::to_string_pretty(&question_only).unwrap(),
    ] {
        assert_eq!(
            display_args(&args(&settings)),
            ["--model", "haiku", "--resume", "x"]
        );
        assert_eq!(
            display_command(&format!("claude --settings {settings} --resume x")),
            "claude --resume x"
        );
    }

    let malformed = format!("{current}garbage");
    let mut custom = current;
    custom["custom"] = json!(true);
    for settings in [malformed, custom.to_string(), r#"{"hooks":"#.to_owned()] {
        let args = args(&settings);
        assert_eq!(display_args(&args), args);
        let command = format!("claude --settings {settings} --resume x");
        assert_eq!(display_command(&command), command);
    }
    assert_eq!(display_args(&["--settings".into()]), ["--settings"]);
}

fn shown(command: yinz_types::command::CommandToRun) -> String {
    yinz_types::input::command::RunCommand::from(yinz_types::input::command::RunCommandAction {
        command: command.path,
        args: command.args,
        ..Default::default()
    })
    .to_string()
}

#[test]
fn pi_display_and_remote_filtering_match_only_the_generated_argument() {
    use crate::pi::{self, EXTENSION_ARGUMENT};
    let generated = format!(
        "/data with spaces/yinz/pi/{EXTENSION_ARGUMENT}/{}",
        pi::PI_EXTENSION_FILE
    );
    for extension in [EXTENSION_ARGUMENT, generated.as_str()] {
        let args: Vec<String> = [
            "--extension",
            "/user/first.ts",
            "--extension",
            extension,
            "--extension",
            "/user/last.ts",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        assert_eq!(
            super::display_args(&args),
            [
                "--extension",
                "/user/first.ts",
                "--extension",
                "/user/last.ts"
            ]
        );
        let command = yinz_types::input::command::RunCommand {
            command: "pi".into(),
            args,
            ..Default::default()
        };
        assert_eq!(
            display_command(&command.to_string()),
            "pi --extension /user/first.ts --extension /user/last.ts"
        );
        let similar = format!("pi --extension {extension}.backup");
        assert_eq!(display_command(&similar), similar);
        let user_args = yinz_types::input::command::RunCommand {
            command: "pi".into(),
            args: vec![
                "--extension".into(),
                "/user/first.ts".into(),
                format!("explain --extension {extension}"),
            ],
            ..Default::default()
        };
        assert_eq!(
            display_command(&user_args.to_string()),
            format!("pi --extension /user/first.ts explain --extension {extension}")
        );
    }
    let mut args = vec![
        "--extension".into(),
        "/user/first.ts".into(),
        "--extension".into(),
        EXTENSION_ARGUMENT.into(),
    ];
    pi::strip_extension(&mut args);
    assert_eq!(args, ["--extension", "/user/first.ts"]);
}

#[test]
fn pi_archive_resumes_use_the_host_extension_path_and_remote_installations() {
    use crate::pi;
    for host in [None, Some("remote-host")] {
        let mut command =
            super::resume_command("pi", "archived", Some("/work"), host, None).unwrap();
        assert!(command
            .args
            .windows(2)
            .any(|args| args == ["--session", "archived"]));
        assert!(command.args.iter().any(|arg| arg == pi::EXTENSION_ARGUMENT));
        if host.is_some() {
            let root = tempfile::tempdir().unwrap();
            pi::prepare_command(&mut command, &crate::test_environment(root.path())).unwrap();
            assert!(!command.args.iter().any(|arg| arg == pi::EXTENSION_ARGUMENT));
        }
    }
}

#[test]
fn claude_launches_override_the_inline_marker_to_match_their_hooks() {
    for hooks in [None, Some(true), Some(false)] {
        let inline = hooks != Some(false);
        let (command, _) = plan(&Spec {
            kind: Some(" ClAuDe ".into()),
            hooks,
            env: [("YINZ_CLAUDE_INLINE_HOOKS".into(), "caller-value".into())].into(),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(command.path.to_str(), Some("env"));
        assert_eq!(
            command.args[0],
            format!("YINZ_CLAUDE_INLINE_HOOKS={}", u8::from(inline))
        );
        assert_eq!(command.args.iter().any(|arg| arg == "--settings"), inline);
    }
}

#[test]
fn pi_launches_use_host_resolved_reporting_and_keep_user_extensions() {
    use crate::pi::{self, EXTENSION_ARGUMENT};
    for hooks in [None, Some(false), Some(true)] {
        for remote in [false, true] {
            let (mut command, _) = plan(&Spec {
                kind: Some("pi".into()),
                hooks,
                model: Some("provider/model".into()),
                effort: Some("none".into()),
                resume: Some("archived-session".into()),
                prompt: Some("review".into()),
                args: vec!["--extension".into(), "/user/report.ts".into()],
                ..Default::default()
            })
            .unwrap();
            assert!(command
                .args
                .windows(2)
                .any(|pair| pair == ["--thinking", "off"]));
            assert!(command
                .args
                .windows(2)
                .any(|pair| pair == ["--session", "archived-session"]));
            assert!(command
                .args
                .windows(2)
                .any(|pair| pair == ["--model", "provider/model"]));
            assert_eq!(command.args.last().map(String::as_str), Some("review"));
            assert_eq!(
                command.args.iter().any(|arg| arg == EXTENSION_ARGUMENT),
                hooks != Some(false)
            );
            if remote {
                command.target = yinz_types::command::PaneTarget::ssh("test-host").unwrap();
                let root = tempfile::tempdir().unwrap();
                pi::prepare_command(&mut command, &crate::test_environment(root.path())).unwrap();
                assert!(!command.args.iter().any(|arg| arg == EXTENSION_ARGUMENT));
            }
            assert!(command
                .args
                .windows(2)
                .any(|pair| pair == ["--extension", "/user/report.ts"]));
        }
    }
    assert!(plan(&Spec {
        kind: Some("pi".into()),
        permission_mode: Some("skip".into()),
        ..Default::default()
    })
    .unwrap_err()
    .contains("pi has no permission mode"));
}

fn environment_plan(spec: Spec) -> Result<Vec<String>, String> {
    use yinz_types::agent::provider::with_snapshot;
    with_snapshot(&[crate::provider_fixture::environment_agent()], || {
        let (command, _) = plan(&spec)?;
        // A spawn refuses a planned command that does not name its agent.
        assert_eq!(
            yinz_types::agent::kind_from_program_and_args(&command.path, &command.args).as_deref(),
            Some("env-agent"),
            "{:?}",
            command.args
        );
        let mut words = vec![command.path.to_str().unwrap().to_owned()];
        words.extend(command.args);
        Ok(words)
    })
}

fn environment_spec(model: &str, effort: &str, permission: &str, env: &[(&str, &str)]) -> Spec {
    let option = |value: &str| (!value.is_empty()).then(|| value.to_owned());
    Spec {
        kind: Some("env-agent".into()),
        model: option(model),
        effort: option(effort),
        permission_mode: option(permission),
        env: env
            .iter()
            .map(|&(name, value)| (name.to_owned(), value.to_owned()))
            .collect(),
        ..Default::default()
    }
}

#[test]
fn provider_environment_launch_options_override_every_declared_request_value() {
    let request = [
        ("AGENT_ASK", "request"),
        ("AGENT_BUDGET", "request"),
        ("AGENT_EFFORT", "request"),
        ("AGENT_MODEL", "request"),
        ("OTHER", "kept"),
    ];
    let requested = |name: &str| format!("{name}=request");
    // Without a choice every request value passes through unchanged.
    assert_eq!(
        environment_plan(environment_spec("", "", "", &request)).unwrap(),
        [
            "env",
            &requested("AGENT_ASK"),
            &requested("AGENT_BUDGET"),
            &requested("AGENT_EFFORT"),
            &requested("AGENT_MODEL"),
            "OTHER=kept",
            "env-agent"
        ]
    );
    // `low` sets no budget, but the variable still belongs to the effort.
    assert_eq!(
        environment_plan(environment_spec("a b", "low", "", &request)).unwrap(),
        [
            "env",
            &requested("AGENT_ASK"),
            "AGENT_EFFORT=low",
            "AGENT_MODEL=m/a b",
            "OTHER=kept",
            "env-agent"
        ]
    );
    let mut spec = environment_spec("", "high", "skip", &[]);
    spec.resume = Some("sid".into());
    spec.prompt = Some("work".into());
    assert_eq!(
        environment_plan(spec).unwrap(),
        [
            "env",
            "AGENT_ASK=0",
            "AGENT_BUDGET=9",
            "AGENT_EFFORT=high",
            "env-agent",
            "--think",
            "--session",
            "sid",
            "--prompt",
            "work"
        ]
    );
    let error = environment_plan(environment_spec("", "max", "", &[])).unwrap_err();
    assert!(error.contains("accepted: high, low"), "{error}");
    let error = environment_plan(environment_spec("", "", "ask", &[])).unwrap_err();
    assert!(error.contains("accepted: skip"), "{error}");
}

#[test]
fn provider_environment_launch_without_templates_still_refuses_options() {
    use yinz_types::agent::provider::with_snapshot;
    let mut provider = crate::provider_fixture::environment_agent();
    provider.launch.clear_environment();
    with_snapshot(&[provider], || {
        for (spec, reason) in [
            (environment_spec("m", "", "", &[]), "selecting a model"),
            (environment_spec("", "low", "", &[]), "accepted: high"),
            (environment_spec("", "", "skip", &[]), "permission mode"),
        ] {
            let error = plan(&spec).unwrap_err();
            assert!(error.contains(reason), "{error}");
        }
        let (command, _) = plan(&environment_spec("", "high", "", &[])).unwrap();
        assert_eq!(command.path.to_str(), Some("env-agent"));
        assert_eq!(command.args, ["--think"]);
    });
}

#[test]
fn provider_environment_launch_options_win_inside_an_explicit_env_wrapper() {
    const CHOSEN: &str = "AGENT_EFFORT=low";
    for (wrapper, expected) in [
        (
            "AGENT_EFFORT=x AGENT_BUDGET=1 AGENT_MODEL=kept env-agent AGENT_EFFORT=prompt",
            "AGENT_MODEL=kept env-agent AGENT_EFFORT=prompt",
        ),
        (
            "-u AGENT_EFFORT -u OTHER --unset AGENT_BUDGET --unset=AGENT_EFFORT -uAGENT_EFFORT env-agent",
            "-u OTHER --unset AGENT_BUDGET env-agent",
        ),
        // `low` sets no budget, so these keep an inherited one from the agent.
        (
            "-u AGENT_BUDGET --unset=AGENT_BUDGET -uAGENT_BUDGET AGENT_BUDGET=1 env-agent",
            "-u AGENT_BUDGET --unset=AGENT_BUDGET -uAGENT_BUDGET env-agent",
        ),
        (
            "-iuAGENT_BUDGET env-agent",
            "-iuAGENT_BUDGET AGENT_EFFORT=low env-agent",
        ),
        (
            "-iu AGENT_BUDGET env-agent",
            "-iu AGENT_BUDGET AGENT_EFFORT=low env-agent",
        ),
        (
            "-C /work -- AGENT_EFFORT=x K=v env AGENT_EFFORT=y /bin/env-agent",
            "-C /work -- K=v env /bin/env-agent",
        ),
        (
            "-i AGENT_EFFORT=x K=v env-agent --flag",
            "-i K=v AGENT_EFFORT=low env-agent --flag",
        ),
        ("- env-agent", "- AGENT_EFFORT=low env-agent"),
        (
            "-iu AGENT_EFFORT env-agent",
            "-i AGENT_EFFORT=low env-agent",
        ),
    ] {
        let mut spec = environment_spec("", "low", "", &[("AGENT_EFFORT", "request")]);
        spec.command = Some("env".into());
        spec.args = wrapper.split(' ').map(str::to_owned).collect();
        let words = environment_plan(spec).unwrap().join(" ");
        // A wrapper that clears its environment also hides the planner's own.
        let outer = if expected.contains(CHOSEN) {
            String::new()
        } else {
            format!("env {CHOSEN} ")
        };
        assert_eq!(words, format!("{outer}env {expected}"), "{wrapper}");
    }
    let mut spec = environment_spec("", "low", "", &[]);
    spec.command = Some("env".into());
    spec.args = vec!["-S".into(), "AGENT_EFFORT=x env-agent".into()];
    let error = environment_plan(spec.clone()).unwrap_err();
    assert!(error.contains("--split-string"), "{error}");
    spec.args = vec!["-iuAGENT_EFFORT".into(), "env-agent".into()];
    let error = environment_plan(spec.clone()).unwrap_err();
    assert!(error.contains("a word of its own"), "{error}");
    // Without a choice the wrapper is the request's own business.
    spec.effort = None;
    spec.args = vec!["AGENT_EFFORT=x".into(), "env-agent".into()];
    assert_eq!(
        environment_plan(spec).unwrap(),
        ["env", "AGENT_EFFORT=x", "env-agent"]
    );
}
