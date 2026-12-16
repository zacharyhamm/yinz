//! Provider hooks use the same CLI path for builtin aliases, Scheme files and manifests.
use std::{
    path::Path,
    process::{Command, Output},
};

fn hooks(root: &Path, args: &[&str]) -> Output {
    hook_command(root, args).output().unwrap()
}

fn hook_command(root: &Path, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_yinz"));
    command
        .arg("--data-dir")
        .arg(root.join("data"))
        .arg("hooks")
        .args(args)
        .current_dir(root)
        .env("HOME", root)
        .env("XDG_CONFIG_HOME", root.join("config"))
        .env("CLAUDE_CONFIG_DIR", root.join("claude"))
        .env("CODEX_HOME", root.join("codex"))
        .env("PI_CODING_AGENT_DIR", root.join("pi"))
        .env("TMPDIR", root)
        .env_remove("YINZ_COMPILATION_WORKER")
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
    std::fs::write(path, format!(
        "(define agent-provider (hash \"kind\" \"fixture-hooks\" \"executable\" \"/usr/bin/true\" \"hooks\" (list (hash \"path\" {hook_path:?} \"content\" {content:?} \"marker\" \"fixture-hook\"))))"
    )).unwrap();
}

#[test]
fn hooks_provider_custom_source_installs_checks_and_removes_owned_hooks() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let source = root.join("custom.scm");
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
fn hooks_provider_builtin_aliases_and_explicit_installed_source_select_distinct_hooks() {
    use std::fs;
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let source = root.join("data/plugins/builtins/agent-opencode.scm");
    let selected = root.join("config/selected/hook");
    let selected_content = "fixture-hook selected source\n";
    let path = root.join("config/opencode/plugin/yinz.js");
    let worker = root.join("worker");
    yinz_test_support::write_warm_script(&worker, "touch \"$0.called\"; exit 1");
    let run = |args: &[&str]| {
        success(
            hook_command(root, args)
                .env("YINZ_COMPILATION_WORKER", &worker)
                .output()
                .unwrap(),
        )
    };
    let embedded = yinz_runtime::builtins::opencode::provider().unwrap();
    let binary = fs::canonicalize(env!("CARGO_BIN_EXE_yinz")).unwrap();
    let content = yinz_agent_runtime::hook_files::render(
        &embedded.hooks[0],
        &binary,
        yinz_server::pty_host::remote::broker::PANE_TOKEN_ENV,
    )
    .unwrap();
    assert!(content.starts_with("// yinz-opencode-plugin v6 "));

    assert!(!source.parent().unwrap().exists());
    let plural = root.join("config/opencode/plugins");
    fs::create_dir_all(plural.parent().unwrap()).unwrap();
    fs::write(&plural, "unrelated file").unwrap();
    let dry = run(&["install", "--agent", "opencode", "--dry-run"]);
    assert!(dry.starts_with("would write "), "{dry}");
    assert!(!path.exists());
    run(&["install", "--agent", "opencode"]);
    assert_eq!(fs::read_to_string(&path).unwrap(), content);
    let repeated = run(&["install", "--agent", "opencode"]);
    assert!(repeated.starts_with("already current "), "{repeated}");
    run(&["uninstall", "--agent", "opencode"]);
    assert!(!path.exists());
    assert_eq!(fs::read_to_string(&plural).unwrap(), "unrelated file");
    fs::remove_file(&plural).unwrap();

    provider(&source, "selected/hook", selected_content);
    for name in ["opencode", "OpenCode", "OPENCODE", "yinz:agent-opencode"] {
        let dry = run(&["install", "--agent", name, "--dry-run"]);
        assert!(
            dry.contains("would write") && dry.contains(path.to_str().unwrap()),
            "{dry}"
        );
        assert!(!path.exists());
        run(&["install", "--agent", name]);
        assert_eq!(fs::read_to_string(&path).unwrap(), content);
        assert!(run(&["status", "--agent", name]).contains("opencode/plugin/yinz.js (current)"));
        fs::write(&path, "// yinz-opencode-plugin v5\n").unwrap();
        run(&["install", "--agent", name]);
        assert_eq!(fs::read_to_string(&path).unwrap(), content);
        assert_eq!(
            fs::read(path.with_extension("js.bak")).unwrap(),
            b"// yinz-opencode-plugin v5\n"
        );
        assert!(!selected.exists());
        run(&["uninstall", "--agent", name]);
        assert!(!path.exists());
    }

    run(&["install", "--agent", "opencode"]);
    let source = source.to_str().unwrap();
    let dry = success(hooks(root, &["install", "--agent", source, "--dry-run"]));
    assert!(
        dry.contains("would write") && dry.contains(selected.to_str().unwrap()),
        "{dry}"
    );
    assert!(!selected.exists());
    success(hooks(root, &["install", "--agent", source]));
    assert_eq!(fs::read_to_string(&selected).unwrap(), selected_content);
    assert!(
        success(hooks(root, &["status", "--agent", source])).contains("selected/hook (current)")
    );
    success(hooks(root, &["uninstall", "--agent", source]));
    assert!(!selected.exists());
    assert_eq!(fs::read_to_string(&path).unwrap(), content);
    run(&["uninstall", "--agent", "opencode"]);

    for selection in [&[][..], &["--agent", "all"][..]] {
        let mut args = vec!["install"];
        args.extend(selection);
        run(&args);
        assert_eq!(fs::read_to_string(&path).unwrap(), content);
        args[0] = "status";
        let output = run(&args);
        assert!(
            output.contains("opencode/plugin/yinz.js (current)"),
            "{output}"
        );
        assert_eq!(output.matches("pane:").count(), 1);
        args[0] = "uninstall";
        run(&args);
        assert!(!path.exists());
    }
    assert!(!root.join("worker.called").exists());
}

#[test]
fn hooks_provider_opencode_upgrade_feedback_identifies_the_selected_hook() {
    use std::fs;
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let source = root.join("data/plugins/builtins/agent-opencode.scm");
    let explicit = source.to_str().unwrap();
    let contents = "// fixture-hook yinz-opencode-plugin customized\n";
    provider(&source, "opencode/plugin/yinz.js", contents);
    success(hooks(root, &["install", "--agent", explicit]));

    let status = success(hooks(root, &["status", "--agent", "opencode"]));
    assert!(status.contains("bundled hook"), "{status}");
    assert!(
        status.contains("agent-opencode.scm with --agent"),
        "{status}"
    );
    assert!(
        status.contains("yinz.js (outdated for bundled hook)"),
        "{status}"
    );
    assert!(!status.contains("run install again"), "{status}");
    let status = success(hooks(root, &["status", "--agent", explicit]));
    assert!(status.contains("yinz.js (current)"), "{status}");
    assert!(!status.contains("bundled hook"), "{status}");

    let bundled = root.join("config/opencode/plugin/yinz.js");
    let backup = bundled.with_extension("js.bak");
    fs::write(bundled.with_file_name("unrelated.js"), "// another plugin").unwrap();
    let replaced = success(hooks(root, &["install", "--agent", "opencode"]));
    assert!(
        replaced.starts_with("wrote ")
            && replaced.contains("previous hook saved to")
            && replaced.contains(backup.to_str().unwrap()),
        "{replaced}"
    );
    let installed = fs::read(&bundled).unwrap();
    assert_ne!(installed, contents.as_bytes());
    assert_eq!(fs::read(&backup).unwrap(), contents.as_bytes());

    let plural = root.join("config/opencode/plugins");
    std::os::unix::fs::symlink("plugin", &plural).unwrap();
    let dry = success(hooks(
        root,
        &["install", "--agent", "opencode", "--dry-run"],
    ));
    assert!(dry.starts_with("already current "), "{dry}");
    let repeated = success(hooks(root, &["install", "--agent", "opencode"]));
    assert!(repeated.starts_with("already current "), "{repeated}");
    assert_eq!(fs::read(&bundled).unwrap(), installed);
    assert_eq!(fs::read(&backup).unwrap(), contents.as_bytes());
    assert_eq!(fs::read_link(&plural).unwrap(), Path::new("plugin"));
    fs::remove_file(&plural).unwrap();
    let removed = success(hooks(root, &["uninstall", "--agent", "opencode"]));
    assert!(removed.starts_with("removed "), "{removed}");
    // The plural hook can exist before the singular directory is created.
    fs::remove_file(&backup).unwrap();
    fs::remove_file(bundled.with_file_name("unrelated.js")).unwrap();
    fs::remove_dir(bundled.parent().unwrap()).unwrap();

    let worker = root.join("worker");
    yinz_test_support::write_warm_script(&worker, "touch \"$0.called\"; exit 1");
    for relative_path in [
        "opencode/plugins/local-yinz.js",
        "opencode/plugin/local-yinz.js",
    ] {
        provider(&source, relative_path, contents);
        success(hooks(root, &["install", "--agent", explicit]));
        let status = success(hooks(root, &["status", "--agent", "yinz:agent-opencode"]));
        assert!(
            status.contains("bundled hook") && status.contains("yinz.js (missing)"),
            "{status}"
        );
        let absent = success(hooks(root, &["uninstall", "--agent", "opencode"]));
        assert!(
            absent.starts_with("already absent ") && absent.contains("opencode/plugin/yinz.js"),
            "{absent}"
        );

        let local = root.join("config").join(relative_path);
        for args in [
            &["install"][..],
            &["install", "--agent", "yinz:agent-opencode", "--dry-run"][..],
        ] {
            let output = hook_command(root, args)
                .env("YINZ_COMPILATION_WORKER", &worker)
                .output()
                .unwrap();
            let error = String::from_utf8_lossy(&output.stderr);
            assert!(
                !output.status.success(),
                "bundled install allowed with {relative_path}"
            );
            assert!(error.contains(local.to_str().unwrap()), "{error}");
            assert!(error.contains(bundled.to_str().unwrap()), "{error}");
            assert!(error.contains("second reporting hook"), "{error}");
            assert!(error.contains("agent-opencode.scm with --agent"), "{error}");
            assert!(!bundled.exists());
            assert_eq!(fs::read(&local).unwrap(), contents.as_bytes());
        }
        success(hooks(root, &["install", "--agent", explicit]));
        assert_eq!(fs::read(&local).unwrap(), contents.as_bytes());
        assert!(!bundled.exists());
        success(hooks(root, &["uninstall", "--agent", explicit]));
        assert!(!local.exists());
    }
    assert!(!root.join("worker.called").exists());
    assert!(root
        .join("pi/extensions")
        .join(yinz_types::agent::PI_EXTENSION_FILE)
        .exists());
    for subcommand in ["install", "status", "uninstall"] {
        let help = success(hooks(root, &[subcommand, "--help"]));
        let help = help.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(
            help.contains("opencode and yinz:agent-opencode select the bundled hook"),
            "{help}"
        );
        assert!(
            help.contains("pass the path to your agent-opencode.scm"),
            "{help}"
        );
    }
}

#[test]
fn hooks_provider_project_rejection_and_all_failure_isolation_are_preserved() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let source = root.join("custom.scm");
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
    let opencode_hook = root.join("config/opencode/plugin/yinz.js");
    assert!(opencode_hook.exists());
    assert!(root.join("codex/hooks.json").exists());
    assert!(root
        .join("pi/extensions")
        .join(yinz_types::agent::PI_EXTENSION_FILE)
        .exists());
    assert_eq!(
        std::fs::read_to_string(root.join("claude/settings.json")).unwrap(),
        "invalid json"
    );
    // Native status reports malformed settings as text; provider ownership errors fail.
    std::fs::write(opencode_hook, "foreign hook").unwrap();
    let output = hooks(root, &["status", "--agent", "all"]);
    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("was not written by this agent provider")
    );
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
            .env("YINZ_COMPILATION_WORKER", root.join("worker"))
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
