use super::*;
use crate::launch::{plan, Spec};

#[test]
fn restart_replaces_prompt_and_session_inside_wrappers_preserving_flags() {
    for (program, prefix) in [
        ("claude", vec![]),
        (
            "yinz",
            strings(&["agent", "claude", "--command", "/opt/claude", "--"]),
        ),
        (
            "env",
            strings(&[
                "-C",
                "/tmp/topic",
                "SETTING=a b",
                "yinz",
                "agent",
                "claude",
                "--command",
                "claude",
                "--",
            ]),
        ),
    ] {
        let flags = strings(&["--model", "X", "--permission-mode", "Y", "--add-dir=/extra"]);
        let original = [
            prefix.clone(),
            flags.clone(),
            strings(&["--resume", "old", "task"]),
        ]
        .concat();
        for session in [None, Some("sid")] {
            let expected = [
                prefix.clone(),
                flags.clone(),
                if session.is_some() {
                    strings(&["--resume", "sid", "P"])
                } else {
                    strings(&["P"])
                },
            ]
            .concat();
            assert_eq!(
                restart_with_prompt(Path::new(program), &original, session, Some("P")).unwrap(),
                expected
            );
        }
    }
}

#[test]
fn restart_distinguishes_option_values_from_separators() {
    crate::provider_fixture::register_samplebot();
    for (kind, options, tail, retained, resume, prompt) in [
        (
            "claude",
            vec!["--system-prompt", "--"],
            vec!["old task"],
            vec![],
            vec!["--resume", "sid"],
            vec!["P"],
        ),
        (
            "claude",
            vec!["--system-prompt", "--"],
            vec!["--", "old task"],
            vec![],
            vec!["--resume", "sid"],
            vec!["P"],
        ),
        (
            "samplebot",
            vec!["-m", "--"],
            vec!["--prompt", "old task"],
            vec![],
            vec!["--session", "sid"],
            vec!["--prompt", "P"],
        ),
        (
            "samplebot",
            vec!["-m", "--"],
            vec!["--prompt", "old task", "--", "-project"],
            vec!["--", "-project"],
            vec!["--session", "sid"],
            vec!["--prompt", "P"],
        ),
    ] {
        let mut wrappers = vec![
            (kind, vec![]),
            ("env", strings(&["--", "SETTING=1", kind])),
            (
                "env",
                strings(&["--", "SETTING=1", "env", "-u", "OLD", kind]),
            ),
            ("env", strings(&["-iu", "OLD", "SETTING=1", kind])),
            ("env", strings(&["-uOLD", "-iuMENu", "SETTING=1", kind])),
        ];
        if kind == "claude" {
            wrappers.push(("yinz", strings(&["agent", kind, "--command", kind, "--"])));
        }
        for (program, prefix) in wrappers {
            let original = [prefix.clone(), strings(&options), strings(&tail)].concat();
            for session in [None, Some("sid")] {
                let expected = [
                    prefix.clone(),
                    strings(&options),
                    if session.is_some() {
                        strings(&resume)
                    } else {
                        vec![]
                    },
                    strings(&prompt),
                    strings(&retained),
                ]
                .concat();
                assert_eq!(
                    restart_with_prompt(Path::new(program), &original, session, Some("P")).unwrap(),
                    expected,
                    "{program}: {original:?}, {session:?}"
                );
            }
        }
    }
}

#[test]
fn a_restart_leaves_one_separator_before_a_prompt_that_starts_with_a_dash() {
    let started = |prompt: &str| {
        let (command, _) = plan(&Spec {
            kind: Some("claude".into()),
            model: Some("X".into()),
            prompt: Some(prompt.into()),
            ..Default::default()
        })
        .unwrap();
        (command.path, command.args)
    };
    let (program, original) = started("- old task");
    let restart = |program: &Path, args: &[String], prompt| {
        restart_with_prompt(program, args, None, Some(prompt)).unwrap()
    };
    let again = restart(&program, &original, "- new task");
    assert_eq!(again, started("- new task").1);
    assert_eq!(restart(&program, &again, "new task"), started("new task").1);

    // Neither the separator of `env` nor the value of an option ends the options of the agent.
    let options = strings(&["--", "SETTING=1", "claude", "--system-prompt", "--"]);
    for old in [vec!["old task"], vec!["--", "- old task"]] {
        let original = [options.clone(), strings(&old)].concat();
        assert_eq!(
            restart(Path::new("env"), &original, "- new task"),
            [options.clone(), strings(&["--", "- new task"])].concat()
        );
    }
}

#[test]
fn managed_codex_restart_rejects_preserved_permission_overrides() {
    for mode in std::iter::once(None).chain(
        crate::launch::CODEX_PERMISSION_MODES
            .iter()
            .copied()
            .map(Some),
    ) {
        for hooks in [true, false] {
            for with_env in [false, true] {
                let spec = Spec {
                    kind: Some("codex".into()),
                    permission_mode: mode.map(str::to_owned),
                    hooks: Some(hooks),
                    prompt: Some("original task".into()),
                    env: if with_env {
                        [("SETTING".into(), "value".into())].into()
                    } else {
                        Default::default()
                    },
                    ..Default::default()
                };
                let (original, _) = plan(&spec).unwrap();
                let (fresh, _) = plan(&Spec {
                    prompt: Some("new task".into()),
                    ..spec
                })
                .unwrap();
                assert_eq!(
                    restart_with_prompt(&original.path, &original.args, None, Some("new task"))
                        .unwrap(),
                    fresh.args
                );
                for session in ["sid", "last"] {
                    let result = restart_with_prompt(
                        &original.path,
                        &original.args,
                        Some(session),
                        Some("new task"),
                    );
                    if hooks && mode.is_some() {
                        let error = result.unwrap_err();
                        assert!(error.contains("managed Codex"), "{error}");
                        assert!(error.contains("fresh"), "{error}");
                    } else {
                        assert!(result.is_ok(), "{mode:?}, {hooks}, {with_env}: {result:?}");
                    }
                }
            }
        }
    }
}

#[test]
fn standalone_codex_resumes_preserve_permission_overrides() {
    for standalone in [
        vec!["--no-daemon"],
        vec!["--add-dir", "/extra"],
        vec!["--add-dir=/extra"],
        vec!["--remote", "unix:///tmp/codex.sock"],
        vec!["--remote=unix:///tmp/codex.sock"],
        vec!["-c", "sandbox_workspace_write.writable_roots=['/extra']"],
        vec!["--config=sandbox_workspace_write.writable_roots=['/extra']"],
    ] {
        for permissions in [
            vec!["--full-auto"],
            vec!["--dangerously-bypass-approvals-and-sandbox"],
            vec!["--ask-for-approval", "never"],
            vec!["--ask-for-approval=never"],
            vec!["-a", "never"],
            vec!["-a=never"],
            vec!["--sandbox", "read-only"],
            vec!["--sandbox=read-only"],
            vec!["-s", "read-only"],
            vec!["-s=read-only"],
        ] {
            for options in [
                [strings(&standalone), strings(&permissions)].concat(),
                [strings(&permissions), strings(&standalone)].concat(),
            ] {
                for (program, prefix) in [
                    ("codex", vec![]),
                    ("yinz", strings(&["agent", "codex", "--"])),
                    (
                        "yinz",
                        strings(&["agent", "codex", "--command", "/opt/codex", "--"]),
                    ),
                    (
                        "env",
                        strings(&["--", "SETTING=value", "yinz", "agent", "codex", "--"]),
                    ),
                ] {
                    for previous in [
                        strings(&["old task"]),
                        strings(&["resume", "old-session", "old task"]),
                    ] {
                        let original = [prefix.clone(), options.clone(), previous].concat();
                        for session in ["session-id", "last"] {
                            let resume = if session == "last" { "--last" } else { session };
                            let expected = [
                                prefix.clone(),
                                strings(&["resume", resume]),
                                options.clone(),
                                strings(&["replacement prompt"]),
                            ]
                            .concat();
                            assert_eq!(
                                restart_with_prompt(
                                    Path::new(program),
                                    &original,
                                    Some(session),
                                    Some("replacement prompt"),
                                )
                                .unwrap(),
                                expected,
                                "{program}: {original:?}, {session}"
                            );
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn codex_restart_validates_options_only_inside_managed_wrappers() {
    for flags in [
        vec!["--full-auto"],
        vec!["--dangerously-bypass-approvals-and-sandbox"],
        vec!["--ask-for-approval", "never"],
        vec!["--ask-for-approval=never"],
        vec!["-a", "never"],
        vec!["-a=never"],
        vec!["--sandbox", "read-only"],
        vec!["--sandbox=read-only"],
        vec!["-s", "read-only"],
        vec!["-s=read-only"],
    ] {
        for prefix in [
            vec!["agent", "codex", "--"],
            vec!["agent", "codex", "--command", "/opt/codex", "--"],
        ] {
            let args = [strings(&prefix), strings(&flags)].concat();
            let error =
                restart_with_prompt(Path::new("yinz"), &args, Some("sid"), None).unwrap_err();
            assert!(
                error.contains(flags[0].split('=').next().unwrap()),
                "{error}"
            );
        }
        assert!(
            restart_with_prompt(Path::new("codex"), &strings(&flags), Some("sid"), None).is_ok()
        );
    }
    for args in [
        vec!["--model", "--full-auto"],
        vec!["--model=--full-auto"],
        vec!["--", "--full-auto"],
        vec!["original task mentions --full-auto"],
    ] {
        let original = [strings(&["agent", "codex", "--"]), strings(&args)].concat();
        assert!(restart_with_prompt(
            Path::new("yinz"),
            &original,
            Some("sid"),
            Some("--full-auto")
        )
        .is_ok());
    }
}

#[test]
fn restart_uses_provider_resume_and_prompt_grammar() {
    crate::provider_fixture::register_samplebot();
    for (program, original, expected) in [
        (
            "codex",
            vec!["--model", "X", "task"],
            vec!["resume", "sid", "--model", "X", "P"],
        ),
        (
            "agy",
            vec!["--model", "X", "--prompt-interactive", "task"],
            vec![
                "--model",
                "X",
                "--conversation",
                "sid",
                "--prompt-interactive",
                "P",
            ],
        ),
        (
            "samplebot",
            vec!["--prompt=task", "--", "-project"],
            vec!["--session", "sid", "--prompt", "P", "--", "-project"],
        ),
        (
            "samplebot",
            vec!["--prompt=task", "-m", "X", "/project"],
            vec!["-m", "X", "/project", "--session", "sid", "--prompt", "P"],
        ),
    ] {
        assert_eq!(
            restart_with_prompt(
                Path::new(program),
                &strings(&original),
                Some("sid"),
                Some("P")
            )
            .unwrap(),
            strings(&expected),
            "{program}"
        );
    }
    assert!(
        restart_with_prompt(Path::new("muse"), &[], Some("sid"), Some("P"))
            .unwrap_err()
            .contains("no opening prompt")
    );
    assert!(restart_with_prompt(
        Path::new("claude"),
        &strings(&["--unknown", "task"]),
        None,
        Some("P")
    )
    .is_err());
    assert_eq!(
        restart_with_prompt(
            Path::new("muse"),
            &strings(&["--model", "X", "task"]),
            Some("sid"),
            None
        )
        .unwrap(),
        strings(&["resume", "sid", "--model", "X"])
    );
}

#[test]
fn provider_restart_keeps_existing_defaults_once_and_positions_resume_first() {
    use crate::provider::{provider, register};
    crate::provider_fixture::register_samplebot();
    let mut custom = (*provider("samplebot").unwrap()).clone();
    custom.kind = "restart-fixture".into();
    custom.executable = "restart-fixture".into();
    custom.launch.args = strings(&["--auto"]);
    custom.launch.resume_before_args = true;
    register(42, custom).unwrap();
    assert_eq!(
        restart_with_prompt(
            Path::new("restart-fixture"),
            &strings(&["--auto", "--model", "X", "--prompt", "task"]),
            Some("sid"),
            Some("P")
        )
        .unwrap(),
        strings(&[
            "--session",
            "sid",
            "--auto",
            "--model",
            "X",
            "--prompt",
            "P"
        ])
    );
}

#[test]
fn pi_restart_removes_prompts_and_session_selectors_with_exact_arity() {
    let args = strings(&[
        "--model",
        "sonnet",
        "-r",
        "--session",
        "old",
        "--fork",
        "forked",
        "--session-id",
        "id",
        "--continue",
        "-e",
        "user.ts",
        "--models",
        "a,b",
        "-t",
        "read",
        "-xt",
        "bash",
        "-n",
        "name",
        "--mode",
        "text",
        "-ne",
        "--",
        "hello",
        "world",
        "@file",
    ]);
    assert_eq!(
        restart_args(Path::new("pi"), &args).unwrap(),
        strings(&[
            "--model", "sonnet", "-e", "user.ts", "--models", "a,b", "-t", "read", "-xt", "bash",
            "-n", "name", "--mode", "text", "-ne"
        ])
    );
    for args in [
        vec!["--print", "prompt"],
        vec!["-p"],
        vec!["--mode", "json"],
        vec!["--mode", "rpc"],
        vec!["--model"],
        vec!["--session", "--model", "sonnet"],
        vec!["--model=sonnet"],
        vec!["--unknown", "value"],
        vec!["--export", "session"],
        vec!["--list-models"],
        vec!["install", "package"],
    ] {
        assert!(
            restart_args(Path::new("pi"), &strings(&args)).is_err(),
            "{args:?}"
        );
    }
}

fn strings(args: &[&str]) -> Vec<String> {
    args.iter().map(|arg| (*arg).to_owned()).collect()
}

#[test]
fn restart_preserves_planned_options_and_environment_without_prompt_or_resume() {
    crate::provider_fixture::register_samplebot();
    for (kind, mode) in [
        ("claude", "skip"),
        ("codex", "full-auto"),
        ("cursor", "force"),
        ("samplebot", "auto"),
        ("muse", "skip"),
        ("agy", "skip"),
        ("agy", "accept-edits"),
    ] {
        for resume in [None, Some("last"), Some("conversation-id")] {
            let mut spec = Spec {
                kind: Some(kind.into()),
                model: Some("chosen-model".into()),
                permission_mode: (kind != "codex" || resume.is_none()).then(|| mode.into()),
                // `muse resume` takes no opening prompt, so the planner refuses
                // the combination; every other kind plans - and restarts - both.
                prompt: (kind != "muse" || resume.is_none()).then(|| "original work".into()),
                resume: resume.map(str::to_owned),
                env: [("SETTING".into(), "a b=c".into())].into(),
                args: if kind == "samplebot" {
                    strings(&["/project with spaces"])
                } else {
                    vec![]
                },
                ..Default::default()
            };
            let (original, _) = plan(&spec).unwrap();
            spec.prompt = None;
            spec.resume = None;
            let (expected, _) = plan(&spec).unwrap();
            let restarted = restart_args(&original.path, &original.args).unwrap();
            assert_eq!(restarted, expected.args, "{kind}: {resume:?}");
            assert_eq!(restart_args(&original.path, &restarted).unwrap(), restarted);
        }
    }
}

#[test]
fn restart_obeys_agent_argument_arity() {
    crate::provider_fixture::register_samplebot();
    for (program, input, expected) in [
        (
            "claude",
            vec![
                "--model",
                "resume",
                "prompt",
                "--permission-mode",
                "plan",
                "--settings",
                "{}",
            ],
            vec![
                "--model",
                "resume",
                "--permission-mode",
                "plan",
                "--settings",
                "{}",
            ],
        ),
        (
            "claude",
            vec![
                "-r",
                "id",
                "-c",
                "--session-id=new-id",
                "--fork-session",
                "--resume-session-at",
                "message",
                "--model=sonnet",
                "--",
                "--literal prompt",
            ],
            vec!["--model=sonnet"],
        ),
        (
            "claude",
            vec!["--resume", "--model", "sonnet", "prompt"],
            vec!["--model", "sonnet"],
        ),
        (
            "codex",
            vec![
                "-c",
                "model_reasoning_effort=\"high\"",
                "resume",
                "--last",
                "--all",
                "prompt",
                "-p",
                "profile",
                "-s",
                "workspace-write",
            ],
            vec![
                "-c",
                "model_reasoning_effort=\"high\"",
                "-p",
                "profile",
                "-s",
                "workspace-write",
            ],
        ),
        (
            "codex",
            vec!["fork", "id", "prompt", "--model=gpt", "--image=image.png"],
            vec!["--model=gpt"],
        ),
        (
            "cursor-agent",
            vec![
                "--resume=id",
                "--continue",
                "--force",
                "a",
                "multiword",
                "prompt",
                "--workspace",
                "/work",
            ],
            vec!["--force", "--workspace", "/work"],
        ),
        (
            "samplebot",
            vec![
                "--prompt=work",
                "-c",
                "-s",
                "id",
                "--fork",
                "-m",
                "provider/model",
                "--",
                "-project",
            ],
            vec!["-m", "provider/model", "--", "-project"],
        ),
        (
            "muse",
            vec![
                "resume",
                "--last",
                "--approval-mode",
                "never",
                "--model",
                "muse-spark",
                "--image=shot.png",
                "--session-id",
                "old-session",
                "--prompt-file",
                "prompt.md",
                "original prompt",
            ],
            vec!["--approval-mode", "never", "--model", "muse-spark"],
        ),
        (
            "muse-bin-1.4.2-R4684.1",
            vec!["--yolo", "work"],
            vec!["--yolo"],
        ),
        (
            "yinz",
            vec![
                "agent",
                "muse",
                "--command",
                "muse",
                "--",
                "resume",
                "abc",
                "--model",
                "m",
            ],
            vec!["agent", "muse", "--command", "muse", "--", "--model", "m"],
        ),
        (
            "/usr/bin/env",
            vec![
                "-i",
                "-u",
                "OLD",
                "-C",
                "/dir",
                "K=V",
                "/usr/bin/env",
                "--",
                "OTHER=1",
                "/opt/bin/codex",
                "--model",
                "gpt",
                "work",
            ],
            vec![
                "-i",
                "-u",
                "OLD",
                "-C",
                "/dir",
                "K=V",
                "/usr/bin/env",
                "--",
                "OTHER=1",
                "/opt/bin/codex",
                "--model",
                "gpt",
            ],
        ),
        (
            "agy",
            vec![
                "--model",
                "chosen-model",
                "--prompt-interactive",
                "work",
                "--mode",
                "plan",
                "--effort",
                "high",
            ],
            vec![
                "--model",
                "chosen-model",
                "--mode",
                "plan",
                "--effort",
                "high",
            ],
        ),
        (
            "agy",
            vec![
                "-i",
                "work",
                "-c",
                "--conversation=conv-123",
                "--dangerously-skip-permissions",
                "--",
                "--literal prompt",
            ],
            vec!["--dangerously-skip-permissions"],
        ),
        ("agy", vec!["--conversation", "conv-1", "work"], vec![]),
        (
            "agy",
            vec!["--add-dir", "/work", "--prompt-interactive", "task"],
            vec!["--add-dir", "/work"],
        ),
        (
            "agy",
            vec!["--add-dir", "/work", "prompt"],
            vec!["--add-dir", "/work"],
        ),
        (
            "agy",
            vec!["--add-dir", "/work", "--add-dir", "/extra dir", "task"],
            vec!["--add-dir", "/work", "--add-dir", "/extra dir"],
        ),
        (
            "agy",
            vec!["--add-dir=/extra", "--prompt-interactive", "work"],
            vec!["--add-dir=/extra"],
        ),
        (
            "antigravity",
            vec![
                "--model",
                "custom",
                "--add-dir",
                "/work",
                "--prompt-interactive",
                "work",
            ],
            vec!["--model", "custom", "--add-dir", "/work"],
        ),
    ] {
        assert_eq!(
            restart_args(Path::new(program), &strings(&input)).unwrap(),
            strings(&expected),
            "{program}: {input:?}"
        );
    }
}

#[test]
fn muse_restart_preserves_workspace() {
    for workspace in [
        strings(&["--workspace", "/project with spaces"]),
        strings(&["--workspace=/project with spaces"]),
    ] {
        for session in [
            strings(&["original prompt"]),
            strings(&["resume", "session-id"]),
        ] {
            for (program, prefix) in [
                ("muse", vec![]),
                (
                    "yinz",
                    strings(&["agent", "muse", "--command", "muse", "--"]),
                ),
            ] {
                let expected = [prefix, workspace.clone()].concat();
                let input = [expected.clone(), session.clone()].concat();
                let restarted = restart_args(Path::new(program), &input).unwrap();
                assert_eq!(restarted, expected);
                assert_eq!(
                    restart_args(Path::new(program), &restarted).unwrap(),
                    expected
                );
            }
        }
    }
    assert_eq!(
        restart_args(Path::new("muse"), &strings(&["--workspace"])).unwrap_err(),
        "missing value for --workspace"
    );
}

#[test]
fn restart_refuses_print_mode_including_env_wrappers() {
    for program in ["claude", "cursor-agent", "agy"] {
        for flag in ["-p", "--print"] {
            assert!(restart_args(Path::new(program), &strings(&[flag, "work"])).is_err());
            assert!(restart_args(
                Path::new("env"),
                &strings(&["SETTING=1", program, flag, "work"])
            )
            .is_err());
        }
    }
    assert!(restart_args(Path::new("agy"), &strings(&["--prompt", "work"])).is_err());
    assert_eq!(
        restart_args(Path::new("codex"), &strings(&["-p", "profile", "work"])).unwrap(),
        strings(&["-p", "profile"])
    );
}

#[test]
fn restart_refuses_unknown_or_ambiguous_commands() {
    crate::provider_fixture::register_samplebot();
    for (program, input) in [
        ("gemini", vec!["work"]),
        ("sh", vec!["-c", "claude work"]),
        ("cursor", vec!["work"]),
        ("codex", vec!["--new-option", "value", "prompt"]),
        ("claude", vec!["--model"]),
        ("claude", vec!["--add-dir", "/work", "prompt"]),
        ("codex", vec!["exec", "work"]),
        ("samplebot", vec!["run", "work"]),
        ("samplebot", vec!["/one", "/two"]),
        ("claude", vec!["one", "two"]),
        ("muse", vec!["exec", "work"]),
        ("muse", vec!["--worktree", "create", "prompt"]),
        ("muse", vec!["--image", "shot.png", "prompt"]),
        ("muse", vec!["one", "two"]),
        ("muse", vec!["resume", "abc", "def"]),
        ("env", vec!["--split-string", "claude work"]),
        ("env", vec!["-u"]),
        ("env", vec!["-iu"]),
        // These flags take the rest of the word, so it unsets nothing.
        ("env", vec!["-C/menu", "claude"]),
        ("env", vec!["-Sclaude -u", "claude"]),
        ("agy", vec!["update"]),
        ("agy", vec!["one", "two"]),
        ("agy", vec!["--add-dir"]),
        ("agy", vec!["--model"]),
    ] {
        assert!(
            restart_args(Path::new(program), &strings(&input)).is_err(),
            "{program}: {input:?}"
        );
    }
}

#[test]
fn resurrection_resumes_exact_session_and_rejects_missing_context() {
    use yinz_types::{
        agent::{AgentInfo, AgentState},
        input::command::RunCommand,
    };
    let agent: AgentInfo = serde_json::from_value(serde_json::json!({
        "kind": "claude", "state": "Exited", "session_id": "saved-session",
        "cwd": "/tmp"
    }))
    .unwrap();
    let mut command = RunCommand {
        command: "claude".into(),
        args: strings(&["--resume", "old-session", "original task"]),
        resume_agent: Some(agent.clone().into()),
        ..Default::default()
    };
    crate::restart::restore_command(&mut command, &test_env()).unwrap();
    assert!(command.args.contains(&"saved-session".to_owned()));
    assert!(!command.args.contains(&"old-session".to_owned()));
    assert!(!command.args.contains(&"original task".to_owned()));
    assert!(command.hold_on_close);
    assert_eq!(
        command.resume_agent.as_ref().unwrap().agent.state,
        AgentState::Exited
    );

    command.resume_agent.as_mut().unwrap().agent.session_id = None;
    assert!(crate::restart::restore_command(&mut command, &test_env())
        .unwrap_err()
        .contains("no session ID"));
    command.resume_agent = Some(agent.into());
    command.resume_agent.as_mut().unwrap().agent.cwd =
        Some("/nonexistent-yinz-resurrection-test".into());
    assert!(crate::restart::restore_command(&mut command, &test_env())
        .unwrap_err()
        .contains("working directory does not exist"));
}

#[test]
fn resurrection_of_shell_agent_uses_provider_and_preserves_target() {
    use yinz_types::{command::PaneTarget, input::command::RunCommand};
    let mut command = RunCommand {
        command: "/bin/sh".into(),
        target: PaneTarget::Ssh {
            host: "remote".into(),
        },
        resume_agent: Some(
            serde_json::from_value(serde_json::json!({
                "kind": "claude", "state": "Exited", "session_id": "saved",
                "cwd": "/remote-only/directory"
            }))
            .unwrap(),
        ),
        ..Default::default()
    };
    crate::restart::restore_command(&mut command, &test_env()).unwrap();
    assert!(command.args.contains(&"saved".to_owned()));
    assert_eq!(
        command.cwd.as_deref(),
        Some(Path::new("/remote-only/directory"))
    );
    assert_eq!(
        command.target,
        PaneTarget::Ssh {
            host: "remote".into()
        }
    );
    let args = command.args.clone();
    crate::restart::restore_command(&mut command, &test_env()).unwrap();
    assert_eq!(
        command.args, args,
        "retry must not accumulate resume arguments"
    );
    command.command = "unknown-wrapper".into();
    assert!(crate::restart::restore_command(&mut command, &test_env())
        .unwrap_err()
        .contains("unsupported"));
}

#[test]
fn resurrection_of_bare_provider_executable_restores_launch_defaults() {
    use crate::provider::{provider, register};
    use yinz_types::input::command::RunCommand;
    crate::provider_fixture::register_samplebot();
    let mut custom = (*provider("samplebot").unwrap()).clone();
    custom.kind = "resurrect-fixture".into();
    custom.executable = "resurrect-fixture".into();
    custom.launch.args = strings(&["--auto"]);
    register(43, custom).unwrap();
    let mut command = RunCommand {
        command: "resurrect-fixture".into(),
        resume_agent: Some(
            serde_json::from_value(serde_json::json!({
                "kind": "resurrect-fixture", "state": "Exited", "session_id": "sid"
            }))
            .unwrap(),
        ),
        ..Default::default()
    };
    crate::restart::restore_command(&mut command, &test_env()).unwrap();
    assert_eq!(command.args, strings(&["--auto", "--session", "sid"]));
}

#[test]
fn resurrection_of_builtins_prepares_reporting_before_resume() {
    use crate::pi;
    use yinz_types::{command::PaneTarget, input::command::RunCommand};

    // An isolated XDG data dir, passed in rather than read from the environment.
    let isolated = tempfile::tempdir().unwrap();
    let env = crate::test_environment(isolated.path());

    for (kind, executable) in [
        ("codex", "codex"),
        ("claude", "claude"),
        ("pi", "pi"),
        ("pi", "/bin/sh"),
    ] {
        for remote in [false, true] {
            let target = if remote {
                PaneTarget::Ssh {
                    host: "remote".into(),
                }
            } else {
                PaneTarget::default()
            };
            let mut command = RunCommand {
                command: executable.into(),
                target: target.clone(),
                resume_agent: Some(
                    serde_json::from_value(serde_json::json!({
                        "kind": kind, "state": "Exited", "session_id": "saved-session"
                    }))
                    .unwrap(),
                ),
                ..Default::default()
            };
            restore_command(&mut command, &env).unwrap();
            assert_eq!(command.target, target);
            assert!(command.args.contains(&"saved-session".to_owned()));
            if !remote {
                match kind {
                    "codex" => {
                        assert_eq!(command.command, Path::new("yinz"));
                        assert!(command.args.starts_with(&strings(&[
                            "agent",
                            "codex",
                            "--command",
                            "codex",
                            "--",
                            "resume",
                        ])));
                    },
                    "claude" => assert!(command.args.windows(2).any(|pair| {
                        pair[0] == "--settings" && pair[1].contains("agent-report")
                    })),
                    "pi" => {
                        let extension = command
                            .args
                            .windows(2)
                            .find(|pair| pair[0] == "--extension")
                            .unwrap();
                        let path = Path::new(&extension[1]);
                        assert_eq!(path, pi::pi_extension_path(&env.xdg_data_dir));
                        assert!(path
                            .canonicalize()
                            .unwrap()
                            .starts_with(isolated.path().canonicalize().unwrap()));
                        assert!(std::fs::read_to_string(path)
                            .unwrap()
                            .contains(pi::PI_EXTENSION_MARKER));
                    },
                    _ => unreachable!(),
                }
            } else if kind == "pi" {
                assert!(!command.args.iter().any(|arg| arg == "--extension"));
            }
            assert!(!command.args.iter().any(|arg| arg == pi::EXTENSION_ARGUMENT));
            let restored = command.clone();
            restore_command(&mut command, &env).unwrap();
            assert_eq!(command, restored, "retries must preserve launch wiring");
        }
    }
}

/// An environment for resumes that never install the pi extension.
fn test_env() -> crate::AgentEnvironment {
    crate::test_environment(Path::new("/nonexistent-yinz-test-root"))
}

#[test]
fn retired_provider_saved_shell_exact_kind() {
    use crate::provider::{provider, with_snapshot};
    use yinz_types::input::command::RunCommand;
    crate::provider_fixture::register_samplebot();
    let mut exact = (*provider("samplebot").unwrap()).clone();
    exact.kind = "opencode".into();
    exact.executable = "/opt/bin/distinct".into();
    exact.launch.args = strings(&["--auto"]);
    let mut helper = exact.clone();
    helper.kind = "helper".into();
    helper.aliases = strings(&["opencode"]);
    let mut basename = helper.clone();
    basename.aliases.clear();
    basename.executable = "/opt/bin/opencode".into();
    let mut shell = RunCommand {
        command: "/bin/sh".into(),
        resume_agent: Some(
            serde_json::from_value(serde_json::json!({
                "kind":"opencode","state":"Exited","session_id":"saved","cwd":"."
            }))
            .unwrap(),
        ),
        ..Default::default()
    };
    let restore = |command: &mut RunCommand| crate::restart::restore_command(command, &test_env());
    for providers in [vec![], vec![helper], vec![basename]] {
        with_snapshot(&providers, || {
            let mut cmd = shell.clone();
            assert!(restore(&mut cmd)
                .unwrap_err()
                .contains("Provider is unavailable"));
            assert_eq!(cmd.command, shell.command);
            assert_eq!(cmd.resume_agent, shell.resume_agent);
            if !providers.is_empty() {
                assert_eq!(crate::kind_of("opencode").as_deref(), Some("helper"));
                cmd.resume_agent.as_mut().unwrap().agent.kind = "helper".into();
                restore(&mut cmd).unwrap();
            }
        });
    }
    with_snapshot(&[exact], || {
        restore(&mut shell).unwrap();
        assert_eq!(shell.command, Path::new("/opt/bin/distinct"));
        assert_eq!(shell.args, strings(&["--auto", "--session", "saved"]));
        let before = shell.clone();
        restore(&mut shell).unwrap();
        assert_eq!(shell, before);
    });
    assert!(restore(&mut shell).is_err());
    shell.resume_agent = None;
    restore(&mut shell).unwrap();
}

#[test]
fn provider_environment_survives_restart_and_restore_once() {
    use yinz_types::{agent::provider::with_snapshot, input::command::RunCommand};
    with_snapshot(&[crate::provider_fixture::environment_agent()], || {
        let (launched, _) = plan(&Spec {
            kind: Some("env-agent".into()),
            model: Some("one".into()),
            effort: Some("high".into()),
            permission_mode: Some("skip".into()),
            prompt: Some("task".into()),
            env: [
                ("AGENT_EFFORT".into(), "stale".into()),
                ("OTHER".into(), "kept".into()),
            ]
            .into(),
            ..Default::default()
        })
        .unwrap();
        let wrapped = |rest: &[&str]| {
            let mut words = strings(&[
                "AGENT_ASK=0",
                "AGENT_BUDGET=9",
                "AGENT_EFFORT=high",
                "AGENT_MODEL=m/one",
                "OTHER=kept",
                "env-agent",
                "--think",
            ]);
            words.extend(strings(rest));
            words
        };
        assert_eq!(launched.args, wrapped(&["--prompt", "task"]));
        let mut args = launched.args;
        for session in ["first", "second"] {
            args = restart_with_prompt(&launched.path, &args, Some(session), None).unwrap();
            assert_eq!(args, wrapped(&["--session", session]));
        }
        args = restart_with_prompt(&launched.path, &args, None, Some("again")).unwrap();
        assert_eq!(args, wrapped(&["--prompt", "again"]));

        let mut command = RunCommand {
            command: launched.path,
            args,
            resume_agent: Some(
                serde_json::from_value(serde_json::json!({
                    "kind": "env-agent", "state": "Exited", "session_id": "saved"
                }))
                .unwrap(),
            ),
            ..Default::default()
        };
        for _ in 0..2 {
            restore_command(&mut command, &test_env()).unwrap();
            assert_eq!(command.command, Path::new("env"));
            assert_eq!(command.args, wrapped(&["--session", "saved"]));
        }
    });
}

#[test]
fn provider_environment_kept_unsets_survive_restart_and_restore() {
    use yinz_types::{agent::provider::with_snapshot, input::command::RunCommand};
    with_snapshot(&[crate::provider_fixture::environment_agent()], || {
        // Only effort `high` sets the budget, so a launch with `low` keeps each unset.
        for unset in [
            &["-u", "AGENT_BUDGET"][..],
            &["--unset=AGENT_BUDGET"],
            &["-uAGENT_BUDGET"],
            &["-iu", "AGENT_BUDGET"],
            &["-iuAGENT_BUDGET"],
        ] {
            let (launched, _) = plan(&Spec {
                kind: Some("env-agent".into()),
                command: Some("env".into()),
                args: [strings(unset), strings(&["env-agent"])].concat(),
                effort: Some("low".into()),
                ..Default::default()
            })
            .unwrap();
            assert!(
                launched
                    .args
                    .windows(unset.len())
                    .any(|words| words == unset),
                "{:?}",
                launched.args
            );
            let with = |rest: &[&str]| [launched.args.clone(), strings(rest)].concat();
            let restart = |session, prompt| {
                restart_with_prompt(&launched.path, &launched.args, session, prompt)
            };
            assert_eq!(restart(Some("s"), None), Ok(with(&["--session", "s"])));
            assert_eq!(restart(None, Some("go")), Ok(with(&["--prompt", "go"])));

            let mut command = RunCommand {
                command: launched.path.clone(),
                args: launched.args.clone(),
                resume_agent: Some(
                    serde_json::from_value(serde_json::json!({
                        "kind": "env-agent", "state": "Exited", "session_id": "saved"
                    }))
                    .unwrap(),
                ),
                ..Default::default()
            };
            restore_command(&mut command, &test_env()).unwrap();
            assert_eq!(command.args, with(&["--session", "saved"]));
        }
    });
}
