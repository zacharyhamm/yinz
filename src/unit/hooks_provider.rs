//! Provider hooks use the same CLI path for static manifest descriptors.
use std::{
    path::Path,
    process::{Command, Output},
};

fn hooks(root: &Path, args: &[&str]) -> Output {
    hook_command(root, args).output().unwrap()
}

fn hook_command(root: &Path, args: &[&str]) -> Command {
    cli(root, "hooks", args)
}

fn skills(root: &Path, args: &[&str]) -> Output {
    cli(root, "skills", args).output().unwrap()
}

fn cli(root: &Path, group: &str, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_yinz"));
    command
        .arg("--data-dir")
        .arg(root.join("data"))
        .arg(group)
        .args(args)
        .current_dir(root)
        .env("HOME", root)
        .env("XDG_CONFIG_HOME", root.join("config"))
        .env("CLAUDE_CONFIG_DIR", root.join("claude"))
        .env("CODEX_HOME", root.join("codex"))
        .env("PI_CODING_AGENT_DIR", root.join("pi"))
        .env("TMPDIR", root)
        .env_remove("YINZ_TEST_WORKER_BINARY")
        .env_remove("YINZ_PANE_REF")
        .env_remove("YINZ_REMOTE_PANE_TOKEN");
    command
}

fn success(output: Output) -> String {
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

fn provider(path: &Path, hook_path: &str, content: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    yinz_test_support::write_warm_script(&path.with_file_name("runner"), "exit 1");
    std::fs::write(
        path,
        "runner \"exec\"\ncommand \"./runner\"\nagent-provider \"./provider.json\"\n",
    )
    .unwrap();
    let descriptor = serde_json::json!({
        "kind": "fixture-hooks", "executable": "/usr/bin/true",
        "hooks": [{"path": hook_path, "content": content, "marker": "fixture-hook"}]
    });
    std::fs::write(path.with_file_name("provider.json"), descriptor.to_string()).unwrap();
}

#[test]
fn agy_hooks_status_checks_the_worker_project_from_another_directory() {
    use std::os::unix::fs::PermissionsExt;

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let worker = root.join("worker");
    let run = |action| {
        success(hooks(
            root,
            &[
                action,
                "--agent",
                "agy",
                "--project-dir",
                worker.to_str().unwrap(),
            ],
        ))
    };
    run("install");
    let status = run("status");
    let events = yinz_types::agent::AGY_HOOK_EVENTS.len();
    assert!(
        status.contains(&format!(
            "{} - {events} of {events} events wired",
            worker.join(".agents/hooks.json").display()
        )),
        "{status}"
    );
    assert!(!status.contains("missing:"), "{status}");
    assert!(status.contains("--agy-status (current)"), "{status}");
    let script = root.join(".gemini/yinz/yinz-hook.sh");
    let current = std::fs::read_to_string(&script).unwrap();
    std::fs::write(&script, current.replace("--agy-status", "--unsupported")).unwrap();
    let broken = run("status");
    assert!(broken.contains("missing: AGY --agy-status"), "{broken}");
    std::fs::write(&script, current.replace("yinz-hook v18 ", "yinz-hook v17 ")).unwrap();
    let stale = run("status");
    assert!(stale.contains("older than this yinz"), "{stale}");
    assert!(stale.contains("missing: current executable AGY hook commands"));
    run("install");
    assert!(!run("status").contains("missing:"));
    for mode in [0o644, 0o645] {
        if mode == 0o645 && nix::unistd::geteuid().is_root() {
            continue;
        }
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(mode)).unwrap();
        assert!(run("status").contains("missing: current executable AGY hook commands"));
    }
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    let settings = worker.join(".agents/hooks.json");
    let contents = std::fs::read_to_string(&settings).unwrap();
    std::fs::write(
        &settings,
        contents.replace("yinz-hook.sh", "stale-yinz-hook.sh"),
    )
    .unwrap();
    assert!(run("status").contains("missing: current executable AGY hook commands"));
}

#[test]
fn agy_status_command_uses_the_installed_reporter_even_with_a_stale_path() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("worker home");
    std::fs::create_dir(&home).unwrap();
    success(hooks(&home, &["install", "--agent", "agy"]));
    yinz_test_support::write_warm_script(&home.join("yinz"), "exit 99");
    let settings = yinz_agent_runtime::launch::agy_status_settings();
    let mut command = Command::new("/bin/sh");
    command
        .arg("-c")
        .arg(settings["statusLine"]["command"].as_str().unwrap())
        .env("HOME", &home)
        .env("PATH", &home)
        .env_remove("YINZ_PANE_REF")
        .env_remove("YINZ_REMOTE_PANE_TOKEN");
    assert!(success(command.output().unwrap()).is_empty());
    let failed = command
        .env("YINZ_PANE_REF", "abcdef012345")
        .output()
        .unwrap();
    assert!(!failed.status.success());
    assert!(String::from_utf8_lossy(&failed.stderr).contains("AGY --agy-status failed"));
}

#[test]
fn hooks_provider_custom_source_installs_checks_and_removes_owned_hooks() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let source = root.join("custom/plugin.kdl");
    provider(
        &source,
        "fixture/hook.sh",
        "# fixture-hook\n__YINZ_SHELL__ --version\n",
    );
    let source = source.to_str().unwrap();
    let path = root.join("config/fixture/hook.sh");

    assert!(success(hooks(root, &["status", "--agent", source])).contains("missing"));
    assert!(
        success(hooks(root, &["install", "--agent", source, "--dry-run"])).contains("would write")
    );
    assert!(!path.exists());
    success(hooks(root, &["install", "--agent", source]));
    let content = std::fs::read_to_string(&path).unwrap();
    assert!(content.contains(env!("CARGO_BIN_EXE_yinz")));
    assert!(!content.contains("__YINZ_SHELL__"));
    success(hooks(root, &["install", "--agent", source]));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), content);
    assert_eq!(
        std::fs::read_to_string(path.with_extension("sh.bak")).unwrap(),
        content
    );
    assert!(success(hooks(root, &["status", "--agent", source])).contains("current"));
    std::fs::write(&path, "# fixture-hook old\n").unwrap();
    assert!(success(hooks(root, &["status", "--agent", source])).contains("outdated"));
    success(hooks(root, &["uninstall", "--agent", source]));
    assert!(!path.exists());

    std::fs::write(&path, "# somebody else's hook\n").unwrap();
    for action in ["install", "uninstall", "status"] {
        let output = hooks(root, &[action, "--agent", source]);
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr)
            .contains("was not written by this agent provider"));
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "# somebody else's hook\n"
        );
    }
}

#[test]
fn hooks_provider_project_rejection_and_all_failure_isolation_are_preserved() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let source = root.join("custom/plugin.kdl");
    provider(&source, "fixture/hook", "fixture-hook\n");
    for agent in [source.to_str().unwrap(), "opencode", "OpenCode"] {
        for flag in ["--project", "--project-dir"] {
            for action in ["install", "uninstall"] {
                let mut args = vec![action, "--agent", agent, flag];
                if flag == "--project-dir" {
                    args.push(root.to_str().unwrap());
                }
                let output = hooks(root, &args);
                assert!(!output.status.success());
                assert!(String::from_utf8_lossy(&output.stderr)
                    .contains("declared home or config paths"));
            }
        }
    }
    assert!(!root.join("config").exists());
    std::fs::create_dir_all(root.join("claude")).unwrap();
    std::fs::write(root.join("claude/settings.json"), "invalid json").unwrap();
    let output = hooks(root, &["install", "--agent", "all"]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("Claude Code"));
    assert!(root.join("codex/hooks.json").exists());
    assert!(root
        .join("pi/extensions")
        .join(yinz_types::agent::PI_EXTENSION_FILE)
        .exists());
    assert_eq!(
        std::fs::read_to_string(root.join("claude/settings.json")).unwrap(),
        "invalid json"
    );
    let output = hooks(root, &["status", "--agent", "all"]);
    assert!(output.status.success());
    let output = String::from_utf8(output.stdout).unwrap();
    assert!(output.contains("pi:"), "{output}");
    assert!(
        output.contains("yinz-agent-report.ts (current)"),
        "{output}"
    );
    assert_eq!(output.matches("pane:").count(), 1);
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn hooks_provider_manifest_inspects_json_without_running_plugin_code() {
    use std::fs;
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    for name in ["build", "runner", "worker"] {
        yinz_test_support::write_warm_script(&root.join(name), "touch \"$0.called\"; exit 1");
    }
    fs::write(
        root.join("plugin.kdl"),
        r#"runner "exec"
command "./runner"
build "./build"
agent-provider "./provider.json"
"#,
    )
    .unwrap();
    let descriptor = root.join("provider.json");
    let hook = root.join("config/demo/hook.sh");
    let json = r##"{
        "kind":"demo-agent",
        "executable":"demo-agent",
        "hooks":[{"path":"demo/hook.sh","marker":"demo-hook","content":"# demo-hook\n__YINZ_SHELL__ --version\n"}]
    }"##;
    fs::write(&descriptor, json).unwrap();
    let run = |args: &[&str]| {
        hook_command(root, args)
            .env("YINZ_TEST_WORKER_BINARY", root.join("worker"))
            .output()
            .unwrap()
    };
    let dry = success(run(&["install", "--agent", "./plugin.kdl", "--dry-run"]));
    assert!(dry.contains("would write"));
    assert!(!hook.exists());
    success(run(&["install", "--agent", "./plugin.kdl"]));
    let binary = fs::canonicalize(env!("CARGO_BIN_EXE_yinz")).unwrap();
    let quoted = binary.to_string_lossy().replace('\'', "'\\''");
    let expected = format!("# demo-hook\n'{quoted}' --version\n");
    assert_eq!(fs::read_to_string(&hook).unwrap(), expected);
    assert!(success(run(&["status", "--agent", "."])).contains("current"));

    for (bad, reason) in [
        ("{".to_owned(), "JSON"),
        (json.replace("demo-agent", "BAD"), "kind"),
    ] {
        fs::write(&descriptor, bad).unwrap();
        let output = run(&["install", "--agent", "."]);
        assert!(!output.status.success());
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(
            error.contains("provider.json") && error.contains(reason),
            "{error}"
        );
        assert_eq!(fs::read_to_string(&hook).unwrap(), expected);
        assert!(!hook.with_extension("sh.bak").exists());
    }
    fs::write(&descriptor, json).unwrap();
    success(run(&["uninstall", "--agent", "."]));
    assert!(!hook.exists());
    for name in ["build", "runner", "worker"] {
        assert!(!root.join(format!("{name}.called")).exists(), "{name} ran");
    }
}

/// A manifest whose runner and build record any run, with this provider JSON beside it.
fn skills_provider(root: &Path, skills: serde_json::Value) {
    for name in ["build", "runner"] {
        yinz_test_support::write_warm_script(&root.join(name), "touch \"$0.called\"; exit 1");
    }
    std::fs::write(
        root.join("plugin.kdl"),
        "runner \"exec\"\ncommand \"./runner\"\nbuild \"./build\"\nagent-provider \"./provider.json\"\n",
    )
    .unwrap();
    let mut descriptor = serde_json::json!({"kind": "demo-agent", "executable": "demo-agent"});
    if !skills.is_null() {
        descriptor["skills"] = skills;
    }
    std::fs::write(root.join("provider.json"), descriptor.to_string()).unwrap();
}

fn failure(output: Output) -> String {
    assert!(!output.status.success());
    String::from_utf8(output.stderr).unwrap()
}

const BUILTINS: &str = "built-in agent (claude, codex, muse, agy, pi, all)";

#[test]
fn unknown_agent_errors_name_the_builtin_agents_and_keep_the_cause() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    std::fs::create_dir(root.join("empty")).unwrap();
    for (agent, cause) in [
        ("cluade", "expected plugin.kdl or a plugin directory"),
        ("./missing/plugin.kdl", "No such file"),
        ("./empty", "plugin.kdl"),
    ] {
        for run in [hooks, skills] {
            let error = failure(run(root, &["install", "--agent", agent]));
            let (message, rest) = error.split_once("readable plugin path: ").unwrap();
            assert!(message.contains(agent), "{error}");
            assert!(message.contains(BUILTINS), "{error}");
            assert!(rest.contains(cause), "{error}");
        }
        for project in [&["--project"][..], &["--project-dir", "."]] {
            let args = [&["install", "--agent", agent][..], project].concat();
            let error = failure(hooks(root, &args));
            assert!(error.contains(BUILTINS), "{error}");
            assert!(error.contains("declared home or config paths"), "{error}");
        }
    }

    // A manifest that exists was not a mistyped name, even when its provider is invalid.
    skills_provider(root, serde_json::Value::Null);
    std::fs::write(root.join("provider.json"), "{").unwrap();
    for agent in [".", "./plugin.kdl"] {
        for error in [
            failure(hooks(root, &["install", "--agent", agent])),
            failure(skills(root, &["install", "--agent", agent])),
            failure(hooks(root, &["install", "--agent", agent, "--project"])),
        ] {
            assert!(!error.contains("built-in agent"), "{error}");
        }
    }
}

const SKILL: &str = include_str!("../../assets/skills/yinz-sessions/SKILL.md");

#[test]
fn skills_provider_installs_into_the_declared_directory_without_running_the_plugin() {
    for (base, expected) in [(None, "config/demo/skills"), (Some("home"), "demo/skills")] {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let mut declared = serde_json::json!({"path": "demo/skills"});
        if let Some(base) = base {
            declared["base"] = base.into();
        }
        skills_provider(root, declared);
        let dir = root.join(expected);
        let path = dir.join("yinz-sessions/SKILL.md");
        let other = dir.join("yinz-agents/SKILL.md");

        let dry = success(skills(root, &["install", "--agent", ".", "--dry-run"]));
        assert_eq!(dry.lines().count(), 4, "{dry}");
        for path in [&path, &other] {
            let line = format!("Would install: {}", path.display());
            assert!(dry.lines().any(|l| l == line), "{dry}");
        }
        assert!(!dir.exists());

        // Either spelling of the plugin works.
        success(skills(root, &["install", "--agent", "./plugin.kdl"]));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), SKILL);
        let again = success(skills(root, &["install", "--agent", "."]));
        assert_eq!(again.matches("Already installed").count(), 4, "{again}");

        // A conflict leaves the whole bundle alone until --force.
        std::fs::write(&path, "mine").unwrap();
        std::fs::remove_file(&other).unwrap();
        for args in [
            &["install", "--agent", "."][..],
            &["install", "--agent", ".", "--dry-run"],
        ] {
            assert!(failure(skills(root, args)).contains("--force"));
        }
        assert!(!other.exists());
        success(skills(
            root,
            &["install", "--agent", ".", "--force", "--dry-run"],
        ));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "mine");
        success(skills(root, &["install", "--agent", ".", "--force"]));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), SKILL);
        assert!(other.exists());

        for builtin in ["claude", "codex", "pi", ".claude", ".codex"] {
            assert!(!root.join(builtin).exists(), "{builtin}");
        }
        for name in ["build", "runner"] {
            assert!(!root.join(format!("{name}.called")).exists(), "{name} ran");
        }
    }
}

#[test]
fn skills_provider_without_a_directory_needs_dest() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    skills_provider(root, serde_json::Value::Null);
    let error = failure(skills(root, &["install", "--agent", "."]));
    assert!(
        error.contains("demo-agent") && error.contains("--dest"),
        "{error}"
    );
    assert!(!root.join("config").exists());
    let dest = ["--dest", "chosen"];
    let install = |agent: &str| {
        let mut args = vec!["install", "yinz-sessions", "--agent", agent];
        args.extend(dest);
        skills(root, &args)
    };
    success(install("."));
    let chosen = root.join("chosen/yinz-sessions/SKILL.md");
    assert_eq!(std::fs::read_to_string(&chosen).unwrap(), SKILL);
    std::fs::remove_file(&chosen).unwrap();

    skills_provider(root, serde_json::json!({"path": "demo/skills"}));
    success(install("."));
    assert!(chosen.exists());
    assert!(!root.join("config").exists());

    // --dest does not make an unknown agent valid.
    std::fs::remove_file(&chosen).unwrap();
    failure(install("./missing"));
    failure(install("opencode"));
    assert!(!chosen.exists());
}

#[test]
fn skills_provider_paths_outside_the_base_are_refused() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let absolute = root.join("escaped");
    for path in [
        "../escaped",
        "demo/../../escaped",
        absolute.to_str().unwrap(),
        "",
        ".",
    ] {
        for base in ["config", "home"] {
            skills_provider(root, serde_json::json!({"base": base, "path": path}));
            for extra in [&[][..], &["--force"], &["--dry-run"]] {
                let args = [&["install", "--agent", "."][..], extra].concat();
                let error = failure(skills(root, &args));
                assert!(error.contains("skills directory"), "{path:?}: {error}");
            }
        }
    }
    assert!(!absolute.exists());
    assert!(!root.join("config").exists());
}

#[test]
fn skills_provider_support_keeps_builtin_destinations_and_help() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    skills_provider(root, serde_json::json!({"path": "demo/skills"}));
    let install = |args: &[&str]| {
        success(skills(
            root,
            &[&["install", "yinz-sessions", "--dry-run"][..], args].concat(),
        ))
    };
    let line = |dir: &str| {
        let path = root.join(dir).join("skills/yinz-sessions/SKILL.md");
        format!("Would install: {}\n", path.display())
    };
    let agents = [
        ("claude", "claude"),
        ("codex", "codex"),
        ("muse", "config/muse"),
        ("agy", ".gemini"),
        ("pi", "pi"),
    ];
    for (agent, dir) in agents {
        assert_eq!(install(&["--agent", agent]), line(dir));
    }
    let all: String = agents.iter().map(|(_, dir)| line(dir)).collect();
    assert_eq!(install(&[]), all);
    assert_eq!(install(&["--agent", "all"]), all);

    let help = success(skills(root, &["install", "--help"]));
    let help = help.split_whitespace().collect::<Vec<_>>().join(" ");
    for text in ["plugin.kdl", "only built-in agents", "--dest", "claude"] {
        assert!(help.contains(text), "{text}: {help}");
    }
}

#[test]
fn retired_provider_hooks_are_untouched() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let files = [
        ("plugin/yinz.js", "// yinz-opencode-plugin v6"),
        ("plugin/hocus.js", "// hocus-opencode-plugin"),
        ("plugins/custom.js", "custom"),
        ("settings.json", "{}"),
    ];
    let old = root.join("config/opencode");
    for (path, text) in files {
        let path = old.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        yinz_test_support::write_warm_script(&path.with_file_name("runner"), "exit 1");
        std::fs::write(path, text).unwrap();
    }
    let stale = root.join("data/plugins/builtins/agent-opencode.scm");
    std::fs::create_dir_all(stale.parent().unwrap()).unwrap();
    provider(&stale, "opencode/plugin/yinz.js", "fixture-hook");
    for action in ["install", "status", "uninstall"] {
        assert!(!success(hooks(root, &[action, "--help"]))
            .to_lowercase()
            .contains("opencode"));
        for name in ["opencode", "yinz:agent-opencode"] {
            assert!(!hooks(root, &[action, "--agent", name]).status.success());
        }
        for args in [&[action][..], &[action, "--agent", "all"][..]] {
            assert!(!success(hooks(root, args))
                .to_lowercase()
                .contains("opencode"));
            for (path, text) in files {
                assert_eq!(std::fs::read_to_string(old.join(path)).unwrap(), text);
            }
        }
    }
}
