use super::agent_control;
use super::agent_launch::wait_for_agent_placement;
use super::run_plugin_command;
use crate::PaneId;
use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;
use std::process;
use std::time::Duration;
use tokio::sync::oneshot;
use yinz_bus::route::NotificationEnd;
use yinz_bus::thread_bus::ThreadSenders;
use yinz_runtime::channels;
use yinz_storage::data_access::DataAccess;
use yinz_types::agent::control::AgentOutcome;
use yinz_types::agent::{AgentLaunchResources, AgentSpawnSpec};
use yinz_types::data::{PermissionType, PluginCommand};
use yinz_types::internal_ids::TerminalId;

fn launch_failure_repository() -> (tempfile::TempDir, PathBuf, DataAccess) {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().canonicalize().unwrap();
    for args in [
        vec!["init", "-b", "main"],
        vec![
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "commit",
            "--allow-empty",
            "-m",
            "initial",
        ],
    ] {
        let output = process::Command::new("git")
            .arg("-C")
            .arg(&root)
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    }
    let data = DataAccess::sqlite(&root.join("data"));
    (directory, root, data)
}

#[test]
fn prepare_agent_uses_shared_project_worktree_default() {
    use project_data::store::{project_def, SHARED};
    use yinz_types::plugin_data::{Mutation, DEFAULT_FETCH_LIMIT};

    let (_directory, root, data) = launch_failure_repository();
    let store = data.plugin_data();
    store
        .define_entity(SHARED, "test", &project_def(), false)
        .unwrap();
    let mut mutations: Vec<_> = (0..DEFAULT_FETCH_LIMIT)
        .map(|index| {
            let name = format!("project-{index}");
            Mutation::put("project")
                .uid(&name)
                .set("name", name)
                .set("root", format!("/project/{index}"))
                .build()
        })
        .collect();
    mutations.push(
        Mutation::put("project")
            .uid("launch-project")
            .set("name", "launch-project")
            .set("root", root.to_str().unwrap())
            .set("worktree_dir", "saved-trees")
            .build(),
    );
    store.apply(SHARED, &mutations).unwrap();

    let branch = "agent-branch";
    let prepared = super::agent_launch::prepare_agent(
        &crate::test_env::test_paths(),
        &AgentSpawnSpec {
            command: Some("/usr/bin/true".into()),
            branch: Some(branch.into()),
            ..Default::default()
        },
        root.clone(),
        None,
        &data,
        &"test-session".into(),
    )
    .unwrap();
    let checkout = root.join("saved-trees").join(branch);
    assert_eq!(prepared.cwd, checkout);
    assert_eq!(prepared.command.cwd.as_ref(), Some(&checkout));
    let output = process::Command::new("git")
        .arg("-C")
        .arg(&checkout)
        .args(["rev-parse", "--show-toplevel", "--abbrev-ref", "HEAD"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert_eq!(
        stdout.lines().collect::<Vec<_>>(),
        [checkout.to_str().unwrap(), branch]
    );
}

#[test]
fn launches_ignore_an_inherited_git_repository() {
    const PROJECT: &str = "YINZ_TEST_INHERITED_GIT_PROJECT";
    const TEST: &str =
        "yinz_exports::agent_spawn_tests::launches_ignore_an_inherited_git_repository";
    if let Some(project) = std::env::var_os(PROJECT) {
        let root = PathBuf::from(project);
        let data = DataAccess::sqlite(&root.join("data"));
        for (branch, worktree) in [("switched", false), ("linked", true)] {
            super::agent_launch::prepare_agent(
                &crate::test_env::test_paths(),
                &AgentSpawnSpec {
                    command: Some("/usr/bin/true".into()),
                    branch: Some(branch.into()),
                    base: Some("main".into()),
                    worktree: Some(worktree),
                    allow_outside_worktree: Some(true),
                    ..Default::default()
                },
                root.clone(),
                None,
                &data,
                &"test-session".into(),
            )
            .unwrap();
        }
        return;
    }

    let (_project_directory, project, _) = launch_failure_repository();
    let (_other_directory, other, _) = launch_failure_repository();
    let git_dir = other.join(".git");
    // The variables must be inherited, and setting them here would reach every other test.
    let launched = process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", TEST, "--nocapture"])
        .env(PROJECT, &project)
        .env("GIT_DIR", &git_dir)
        .env("GIT_COMMON_DIR", &git_dir)
        .env("GIT_WORK_TREE", &other)
        .env("GIT_INDEX_FILE", git_dir.join("index"))
        .env("GIT_OBJECT_DIRECTORY", git_dir.join("objects"))
        .output()
        .unwrap();

    let git = |root: &std::path::Path, args: &[&str]| {
        let output = process::Command::new("git")
            .arg("-C")
            .arg(root)
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    };
    let branches = ["branch", "--format=%(refname:short)"];
    assert_eq!(git(&other, &branches), "main\n", "{launched:?}");
    assert_eq!(git(&other, &["symbolic-ref", "--short", "HEAD"]), "main\n");
    assert!(launched.status.success(), "{launched:?}");
    assert_eq!(git(&project, &branches), "linked\nmain\nswitched\n");
    assert_eq!(
        git(&project, &["symbolic-ref", "--short", "HEAD"]),
        "switched\n"
    );
}

#[test]
fn checkout_hooks_receive_current_session_for_plugin_and_agent_launches() {
    let inherited_name = std::env::var_os("YINZ_SESSION_NAME");
    let (_directory, root, data) = launch_failure_repository();
    let hook_dir = root.join("hooks");
    std::fs::create_dir(&hook_dir).unwrap();
    let configured = process::Command::new("git")
        .arg("-C")
        .arg(&root)
        .args(["config", "core.hooksPath"])
        .arg(&hook_dir)
        .status()
        .unwrap();
    assert!(configured.success());
    let record = root.join("hook-environment");
    yinz_test_support::write_warm_script(
        &hook_dir.join("post-checkout"),
        &format!(
            "if [ \"$#\" -eq 3 ]; then printf '%s|%s\\n' \"$YINZ\" \"$YINZ_SESSION_NAME\" >> '{}'; fi\n",
            record.display().to_string().replace('\'', "'\"'\"'")
        ),
    );
    let state = yinz_runtime::envs::SessionState::new("startup-session".into());
    let mut env = crate::test_env::test_env();
    env.plugin_cwd = root.clone();
    env.server_session = crate::ServerSession::Shared(state.clone());
    state.set("plugin-renamed".into());
    super::agent_launch::prepare_git_checkout(
        &env,
        "/host".into(),
        yinz_types::command::GitCheckout::NewBranch {
            branch: "plugin-branch".into(),
            base: "main".into(),
        },
    )
    .unwrap();
    state.set("agent-renamed".into());
    super::agent_launch::prepare_agent(
        &crate::test_env::test_paths(),
        &AgentSpawnSpec {
            command: Some("/usr/bin/true".into()),
            branch: Some("agent-branch".into()),
            base: Some("main".into()),
            ..Default::default()
        },
        root,
        None,
        &data,
        &state.current(),
    )
    .unwrap();
    assert_eq!(
        std::fs::read_to_string(record).unwrap(),
        "0|plugin-renamed\n0|agent-renamed\n"
    );
    assert_eq!(std::env::var_os("YINZ_SESSION_NAME"), inherited_name);
}

#[test]
fn agent_spawn_registration_failure_retains_created_pane_and_checkout() {
    let (tx, rx) = channels::unbounded();
    drop(rx);
    let senders = ThreadSenders {
        context: Some(crate::test_env::test_context()),
        to_screen: Some(yinz_runtime::channels::SenderWithContext::new(tx)),
        ..Default::default()
    };
    let spawned = yinz_types::agent::SpawnedAgent {
        pane_id: yinz_types::pane_id::PaneId::Terminal(TerminalId::new(17)),
        cwd: Some("/actual/checkout".into()),
        branch: Some("actual-branch".into()),
        ..Default::default()
    };
    let response = agent_control::register_spawned_agent(&senders, spawned.clone());
    assert_eq!(
        response.outcome,
        yinz_types::agent::control::AgentOutcome::Failed
    );
    assert_eq!(response.spawned, Some(spawned));
    assert!(response
        .message
        .unwrap()
        .contains("launch registration was not acknowledged"));
}

fn provider_manifest(root: &std::path::Path) -> yinz_config::plugins::PluginConfig {
    let path = root.join("plugin.kdl");
    std::fs::write(&path, "runner \"exec\"\ncommand \"demo\"\n").unwrap();
    let run =
        yinz_runtime::plugin_location::run_plugin_from_url(&format!("file:{}", path.display()))
            .unwrap();
    yinz_config::plugins::PluginConfig::from_run_plugin(&run).unwrap()
}

#[test]
fn agent_provider_registration_is_permissioned_owned_and_released() {
    use yinz_types::agent::provider::{provider, AgentProvider};
    let mut first = crate::test_env::test_env();
    let mut second = crate::test_env::test_env();
    // Workers share a plugin instance, but each isolate owns its own registrations.
    second.instance_id = first.instance_id;

    let definition = AgentProvider {
        kind: "host-fixture-agent".into(),
        executable: "host-fixture-agent".into(),
        ..Default::default()
    };
    let response = run_plugin_command(
        &mut first,
        PluginCommand::RegisterAgentProvider(definition.clone()),
    );
    assert!(response
        .unwrap_err()
        .to_string()
        .contains("Permission denied"));
    assert!(provider(&definition.kind).is_none());
    for env in [&mut first, &mut second] {
        *env.permissions.lock().unwrap() = Some(HashSet::from([PermissionType::RunCommands]));
    }
    let response = run_plugin_command(
        &mut first,
        PluginCommand::RegisterAgentProvider(definition.clone()),
    );
    assert!(response
        .unwrap_err()
        .to_string()
        .contains("builtin or manifest plugin instance"));
    first.generation = Some(41);
    for extension in ["js", "scm", "ss", "sld"] {
        first.resolved_source_path = Some(format!("fixture.{extension}").into());
        let response = run_plugin_command(
            &mut first,
            PluginCommand::RegisterAgentProvider(definition.clone()),
        );
        assert!(response
            .unwrap_err()
            .to_string()
            .contains("builtin or manifest plugin instance"));
    }
    first.resolved_source_path = None;
    let root = tempfile::tempdir().unwrap();
    first.plugin_config = provider_manifest(root.path());
    second.plugin_config = first.plugin_config.clone();
    let response = run_plugin_command(
        &mut first,
        PluginCommand::RegisterAgentProvider(definition.clone()),
    );
    assert!(response.unwrap_err().to_string().contains("shared true"));
    for (generation, env) in [(41, &mut first), (42, &mut second)] {
        env.generation = Some(generation);
        env.plugin_config.initial_userspace_configuration =
            yinz_types::input::layout::PluginUserConfiguration::new(BTreeMap::from([(
                "shared".into(),
                "true".into(),
            )]));
    }
    let response = run_plugin_command(
        &mut first,
        PluginCommand::RegisterAgentProvider(definition.clone()),
    );
    assert!(response
        .unwrap()
        .expect_json()
        .as_array()
        .unwrap()
        .contains(&serde_json::to_value(&definition).unwrap()));
    // Plugins built before the field existed reject it, so no provider list carries it.
    let declared = AgentProvider {
        skills: Some(yinz_types::agent::provider::AgentSkillsDirectory {
            path: "demo/skills".into(),
            ..Default::default()
        }),
        ..definition.clone()
    };
    for command in [
        PluginCommand::RegisterAgentProvider(declared),
        PluginCommand::GetAgentProviders,
    ] {
        let reply = run_plugin_command(&mut first, command)
            .unwrap()
            .expect_json();
        let list = reply.as_array().unwrap();
        assert!(list.contains(&serde_json::to_value(&definition).unwrap()));
        assert!(list.iter().all(|provider| provider.get("skills").is_none()));
    }
    let response = run_plugin_command(
        &mut second,
        PluginCommand::RegisterAgentProvider(definition.clone()),
    );
    assert!(response.unwrap_err().to_string().contains("conflict"));
    second.clear_agent_providers();
    assert!(provider(&definition.kind).is_some());
    first.clear_agent_providers();
    assert!(provider(&definition.kind).is_none());
    let response = run_plugin_command(
        &mut second,
        PluginCommand::RegisterAgentProvider(definition.clone()),
    );
    response.unwrap();
    first.clear_agent_providers();
    assert!(
        provider(&definition.kind).is_some(),
        "old instance cleanup cannot clear its replacement"
    );
    second.clear_agent_providers();
    second
        .unavailable
        .store(true, std::sync::atomic::Ordering::Release);
    let response = run_plugin_command(
        &mut second,
        PluginCommand::RegisterAgentProvider(definition.clone()),
    );
    assert!(response
        .unwrap_err()
        .to_string()
        .contains("no longer available"));
    assert!(provider(&definition.kind).is_none());
}

#[test]
fn provider_environment_registration_is_checked_before_it_takes_effect() {
    use yinz_types::agent::provider::{provider, AgentProvider};
    let mut env = crate::test_env::test_env();
    let root = tempfile::tempdir().unwrap();
    *env.permissions.lock().unwrap() = Some(HashSet::from([PermissionType::RunCommands]));
    env.plugin_config = provider_manifest(root.path());
    env.plugin_config.initial_userspace_configuration =
        yinz_types::input::layout::PluginUserConfiguration::new(BTreeMap::from([(
            "shared".into(),
            "true".into(),
        )]));
    env.generation = Some(43);
    let mut register_with = |name: &str, reset: &str| {
        let definition: AgentProvider = serde_json::from_value(serde_json::json!({
            "kind": "env-fixture-agent", "executable": "env-fixture-agent",
            "launch": {"model_env": {name: "{value}"}},
            "input": {"slash_commands": true, "reset_command": reset}
        }))
        .unwrap();
        run_plugin_command(&mut env, PluginCommand::RegisterAgentProvider(definition))
    };
    let error = register_with("AGENT_MODEL", "/new\n").unwrap_err();
    assert!(error.to_string().contains("reset command"), "{error}");
    assert!(provider("env-fixture-agent").is_none());
    let mut register = |name: &str| register_with(name, "/new");
    for name in ["YINZ_SOCKET_DIR", "PATH", "NOT-VALID"] {
        let error = register(name).unwrap_err().to_string();
        assert!(error.contains(name), "{error}");
        assert!(provider("env-fixture-agent").is_none());
    }
    register("AGENT_MODEL").unwrap();
    let registered = provider("env-fixture-agent").unwrap();
    assert_eq!(registered.launch.model_env["AGENT_MODEL"], "{value}");
    let input = registered.input.as_ref().unwrap();
    assert!(input.slash_commands);
    assert_eq!(input.reset_command.as_deref(), Some("/new"));
    env.clear_agent_providers();
}

#[test]
fn agent_placement_timeout_preserves_known_tab_and_checkout_without_cancelling_the_launch() {
    use yinz_types::internal_ids::TabId;
    let resources = AgentLaunchResources {
        tab_id: Some(TabId::new(7)),
        created_tab_id: Some(TabId::new(7)),
        cwd: Some("/repo/review".into()),
        branch: Some("review".into()),
        ..Default::default()
    };
    let (tx, rx) = oneshot::channel();
    let mut completion = NotificationEnd::new(tx);
    completion.wait_for_agent_start = true;
    let response = wait_for_agent_placement(rx, &resources, Duration::ZERO)
        .unwrap_err()
        .into_response();
    assert_eq!(response.outcome, AgentOutcome::TimedOut);
    assert_eq!(response.launch_resources, Some(resources));
    assert!(response.message.unwrap().contains("late placement"));
    // The pending startup/layout still owns its notification and can finish after this reply.
    completion.set_affected_pane_id(PaneId::Terminal(TerminalId::new(17)));
    completion.complete_pane_placement(TabId::new(7));
}

#[test]
fn project_provider_registration_requires_permissions_shared_manifest_and_owned_generation() {
    use yinz_types::project_provider::{providers, ProjectProvider};
    let mut env = crate::test_env::test_env();

    let definition = ProjectProvider {
        id: "host-project-fixture".into(),
        priority: 7,
        plugin_id: 999,
        generation: 999,
    };
    let response = run_plugin_command(
        &mut env,
        PluginCommand::RegisterProjectProvider(definition.clone()),
    );
    assert!(response
        .unwrap_err()
        .to_string()
        .contains("Permission denied"));
    *env.permissions.lock().unwrap() = Some(HashSet::from([PermissionType::RunCommands]));
    let response = run_plugin_command(
        &mut env,
        PluginCommand::RegisterProjectProvider(definition.clone()),
    );
    assert!(response
        .unwrap_err()
        .to_string()
        .contains("builtin or manifest plugin instance"));
    env.generation = Some(51);
    let root = tempfile::tempdir().unwrap();
    env.plugin_config = provider_manifest(root.path());
    let response = run_plugin_command(
        &mut env,
        PluginCommand::RegisterProjectProvider(definition.clone()),
    );
    assert!(response.unwrap_err().to_string().contains("shared true"));
    env.plugin_config.initial_userspace_configuration =
        yinz_types::input::layout::PluginUserConfiguration::new(BTreeMap::from([(
            "shared".into(),
            "true".into(),
        )]));
    let response = run_plugin_command(&mut env, PluginCommand::RegisterProjectProvider(definition));
    response.unwrap();
    let provider = providers()
        .into_iter()
        .find(|p| p.id == "host-project-fixture")
        .unwrap();
    assert_eq!(provider.generation, 51);
    assert_eq!(provider.plugin_id, env.plugin_id.get());
    let response = run_plugin_command(
        &mut env,
        PluginCommand::PublishProjectLocations(serde_json::json!({"providers":[],"locations":{}})),
    );
    assert!(response
        .unwrap_err()
        .to_string()
        .contains("only the builtin"));
    env.clear_agent_providers();
    assert!(!providers().iter().any(|p| p.id == "host-project-fixture"));
}

/// Only a checkout that was just prepared for the command is worth refusing the start for. The
/// folder of an SSH command is on the other machine.
#[test]
fn a_command_in_a_prepared_checkout_requires_its_folder() {
    use yinz_bus::pty::PtyInstruction;
    use yinz_types::command::{CommandToRun, PaneTarget};
    use yinz_types::input::command::TerminalAction;

    let local = || PaneTarget::Local;
    for (target, prepared, required) in [
        (local(), true, true),
        (local(), false, false),
        (PaneTarget::ssh("build").unwrap(), true, false),
    ] {
        let mut env = crate::test_env::test_env();
        let (to_pty, pty) = channels::unbounded();
        env.senders.to_pty = Some(channels::SenderWithContext::new(to_pty));
        let host = std::thread::spawn(move || {
            let (instruction, _) = pty.recv_timeout(Duration::from_secs(30)).unwrap();
            let PtyInstruction::SpawnTerminal(
                Some(TerminalAction::RunCommand(command)),
                _,
                _,
                _,
                _,
                Some(mut completion),
                _,
            ) = instruction
            else {
                panic!("expected a terminal spawn, got {instruction:?}");
            };
            completion.set_affected_pane_id(PaneId::Terminal(TerminalId::new(7)));
            command
        });
        let command = CommandToRun {
            path: "/usr/bin/true".into(),
            cwd: Some("/project".into()),
            target: target.clone(),
            ..Default::default()
        };
        super::pane_creation::spawn_command_pane_near_plugin(
            &env,
            command,
            BTreeMap::new(),
            None,
            prepared,
            false,
        )
        .unwrap();
        let command = host.join().unwrap();
        assert_eq!(command.require_cwd, required, "{target:?}, {prepared}");
    }
}
