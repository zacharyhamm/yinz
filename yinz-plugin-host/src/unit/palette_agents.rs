use super::super::agent_launch::TILED;
use super::*;
use crate::{PaneId, TerminalId};
use std::sync::{atomic::AtomicBool, Arc};
use std::{fs, process, thread};
use yinz_bus::command_palette::AgentSpawn;
use yinz_bus::pty::ClientTabIndexOrPaneId;
use yinz_runtime::channels::{unbounded, SenderWithContext};
use yinz_types::agent::control::AgentOutcome;
use yinz_types::data::PaneInfoProcess;
use yinz_types::input::command::{RunCommand, TerminalAction};
use yinz_types::internal_ids::DataRevision;
use yinz_types::internal_ids::{ClientId, HostId, TabId};
use yinz_types::plugin_data::REV_ABSENT;

#[test]
fn live_agent_labels_use_the_exact_checkout_branch() {
    use project_data::{
        location::Location,
        projects::{self, Repository, WorktreeStatus},
    };
    use yinz_bus::command_palette::{AgentLabelSource, AgentLabels};

    let mut project = projects::validate("project", "/work/root").unwrap();
    project.remote = Some("git@example.com:team/repo.git".into());
    let mut registry = [(project.name.clone(), project)].into();
    let local = Location::local("/work/linked");
    let remote = Location::new(Some("builder"), "/work/linked");
    let repository = Repository {
        root: local.path.clone(),
        remote: Some("git@example.com:team/repo.git".into()),
        worktree_status: Some(WorktreeStatus::Linked),
        branch: Some("topic/雪".into()),
        ..Default::default()
    };
    let mut repositories = [
        (local.clone(), repository.clone()),
        (
            remote.clone(),
            Repository {
                host: remote.host.clone(),
                branch: Some("remote-topic".into()),
                ..repository
            },
        ),
    ]
    .into();
    let sources = || {
        [
            ("local", Some(local.clone())),
            ("peer-session", Some(local.clone())),
            ("remote", Some(remote.clone())),
            ("unknown", Some(Location::local("/unknown"))),
            ("nested", Some(Location::local("/work/linked/subdir"))),
            ("no-cwd", None),
        ]
        .into_iter()
        .map(|(id, location)| AgentLabelSource {
            id: id.into(),
            host: location.as_ref().and_then(|location| location.host.clone()),
            cwd: location.map(|location| location.path),
            run: None,
        })
        .collect()
    };
    let labels = resolve_labels(sources(), &registry, &repositories);
    assert_eq!(
        labels["local"],
        AgentLabels {
            project: "project".into(),
            branch: "topic/雪".into(),
            ..Default::default()
        }
    );
    assert_eq!(labels["peer-session"], labels["local"]);
    assert_eq!(
        labels["remote"],
        AgentLabels {
            project: "project".into(),
            branch: "remote-topic".into(),
            ..Default::default()
        }
    );
    assert_eq!(labels["unknown"], AgentLabels::default());
    // A checkout inside another directory can have a different branch.
    assert!(labels["nested"].branch.is_empty());
    assert!(!labels.contains_key("no-cwd"));

    registry.get_mut("project").unwrap().name = "renamed".into();
    repositories.get_mut(&local).unwrap().branch = Some("new-branch".into());
    let labels = resolve_labels(sources(), &registry, &repositories);
    assert_eq!(
        labels["local"],
        AgentLabels {
            project: "renamed".into(),
            branch: "new-branch".into(),
            ..Default::default()
        }
    );
    registry.clear();
    let labels = resolve_labels(sources(), &registry, &repositories);
    assert_eq!(labels["local"].project, "");
    assert_eq!(labels["local"].branch, "new-branch");
}

fn repository() -> (tempfile::TempDir, DataAccess) {
    // Opening and filling each database syncs it several times.
    repository_in(&yinz_test_support::synced_fixture_parent())
}

fn repository_in(parent: &Path) -> (tempfile::TempDir, DataAccess) {
    let temp = tempfile::tempdir_in(parent).unwrap();
    let fixture_git = |args: &[&str]| {
        // Ignore inherited config sources, including config-defined hooks that do not use hooksPath.
        let output = process::Command::new("git")
            .current_dir(temp.path())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env_remove("GIT_CONFIG_COUNT")
            .env_remove("GIT_CONFIG_PARAMETERS")
            .args([
                "-c",
                "core.fsmonitor=false",
                "-c",
                "core.hooksPath=/dev/null",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    };
    fixture_git(&["init", "-b", "main", "--template="]);
    fixture_git(&[
        "-c",
        "user.name=Test",
        "-c",
        "user.email=test@example.com",
        "commit",
        "--allow-empty",
        "-m",
        "initial",
    ]);
    let data = DataAccess::sqlite(&temp.path().join("data"));
    for definition in project_data::store::shared_defs() {
        data.plugin_data()
            .define_entity(project_data::store::SHARED, "test", &definition, false)
            .unwrap();
    }
    register_project(&data, "project", temp.path());
    (temp, data)
}

fn register_project(data: &DataAccess, name: &str, root: &Path) {
    let mut project = project_data::projects::validate(name, root.to_str().unwrap()).unwrap();
    project.remote = Some("git@example.com:team/repository.git".into());
    project.worktree_dir = Some("custom-checkouts".into());
    data.plugin_data()
        .apply(
            project_data::store::SHARED,
            &[project_data::projects::to_mutation(&project)],
        )
        .unwrap();
}

fn git(root: &Path, args: &[&str]) -> String {
    let output = process::Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout).unwrap()
}

fn request(root: &Path, action: AgentAction) -> AgentRequest {
    AgentRequest {
        timezone: yinz_runtime::client_time::ClientTimeZone::from_client(Some("UTC")),
        client: ClientId::new(1),
        opening: 1,
        step: 1,
        source: PaneInfo {
            id: PaneId::Terminal(TerminalId::new(1)),
            process: PaneInfoProcess {
                cwd: root.to_str().map(str::to_owned),
                ..Default::default()
            },
            ..Default::default()
        },
        terminal_source: Some(yinz_bus::os_input_output::TerminalSource {
            terminal_id: TerminalId::new(1),
            reference: yinz_bus::os_input_output::TerminalSourceRef::new_opaque(),
        }),
        action,
        values: vec![],
        active: Arc::new(AtomicBool::new(true)),
    }
}

fn run(request: &AgentRequest, data: &DataAccess) -> (Result<AgentReply, String>, Vec<RunCommand>) {
    run_with_reservation(request, data, || {})
}

fn run_with_reservation(
    request: &AgentRequest,
    data: &DataAccess,
    on_reserve: impl Fn() + Send,
) -> (Result<AgentReply, String>, Vec<RunCommand>) {
    let (screen_tx, screen_rx) = unbounded();
    let (pty_tx, pty_rx) = unbounded();
    let senders = ThreadSenders {
        context: Some(crate::test_env::test_context()),
        to_screen: Some(SenderWithContext::new(screen_tx)),
        to_pty: Some(SenderWithContext::new(pty_tx)),
        ..Default::default()
    };
    thread::scope(|scope| {
        let source = request.source.clone();
        let runtime = senders.launches.clone();
        let placement = match &request.action {
            AgentAction::LaunchOnHost(launch) => &launch.spawn.placement,
            AgentAction::NewProject(spawn)
            | AgentAction::ProjectFolder { spawn, .. }
            | AgentAction::Checkout { spawn, .. } => &spawn.placement,
            _ => &AgentPlacement::Automatic,
        };
        scope.spawn(move || {
            let lifetime = Arc::new(());
            while let Ok((instruction, _)) = screen_rx.recv() {
                match instruction {
                    ScreenInstruction::GetPaneInfo {
                        response_channel, ..
                    } => {
                        response_channel.send(Some(source.clone())).unwrap();
                    },
                    ScreenInstruction::ResolveAgentTab {
                        placement: actual,
                        reply,
                        ..
                    } => {
                        assert_eq!(&actual, placement);
                        reply
                            .send(Ok(yinz_bus::route::AgentTabPlacement {
                                tab_id: TabId::new(2),
                                lifetime: Arc::downgrade(&lifetime),
                                created: true,
                                controller_ref: None,
                                stack_controller: None,
                            }))
                            .unwrap();
                    },
                    ScreenInstruction::CleanupAgentTab(_, reply) => reply.send(true).unwrap(),
                    ScreenInstruction::AgentSpawned(_) | ScreenInstruction::ClosePane(..) => {},
                    ScreenInstruction::ReleaseAgentLaunch { terminal_id, reply } => {
                        runtime.gate(terminal_id).unwrap().layout_released();
                        reply.send(true).unwrap();
                    },
                    ScreenInstruction::RegisterAgentLaunch { spawned, reply } => {
                        if let PaneId::Terminal(id) = spawned.pane_id {
                            runtime.gate(id).unwrap().registered();
                        }
                        reply.send(true).unwrap();
                    },
                    ScreenInstruction::CommitAgentLaunch { terminal_id, reply } => {
                        reply
                            .send(runtime.gate(terminal_id).unwrap().handoff())
                            .unwrap();
                    },
                    _ => panic!("unexpected screen instruction {instruction:?}"),
                }
            }
        });
        let expected_target = if matches!(request.action, AgentAction::Duplicate { .. }) {
            ClientTabIndexOrPaneId::PaneId(request.source.id)
        } else if *placement != AgentPlacement::Automatic {
            ClientTabIndexOrPaneId::TabIndexNoFocus(TabId::new(2))
        } else {
            ClientTabIndexOrPaneId::ClientIdNoFocus(request.client)
        };
        let expected_source = matches!(request.action, AgentAction::Duplicate { .. })
            .then(|| request.terminal_source.clone())
            .flatten();
        let runtime = senders.launches.clone();
        let worker = scope.spawn(move || {
            let mut commands = Vec::new();
            while let Ok((instruction, _)) = pty_rx.recv() {
                if let PtyInstruction::ClosePane(PaneId::Terminal(id), _) = instruction {
                    runtime.gate(id).unwrap().cleaned();
                    continue;
                }
                if let PtyInstruction::StartAgentReservation {
                    terminal_id,
                    command,
                    completion: _completion,
                } = instruction
                {
                    let gate = runtime.gate(terminal_id).unwrap();
                    assert!(gate.claim());
                    gate.running();
                    commands.push(command);
                    continue;
                }
                let PtyInstruction::SpawnTerminal(
                    Some(TerminalAction::RunCommand(command)),
                    _,
                    placement,
                    _,
                    target,
                    Some(mut completion),
                    _,
                ) = instruction
                else {
                    panic!("unexpected pty instruction");
                };
                assert_eq!(target, expected_target);
                assert_eq!(completion.agent_source, expected_source);
                assert_eq!(placement, TILED);
                assert!(command.hold_on_start);
                on_reserve();
                let terminal = TerminalId::new(42);
                let gate = completion.launch.as_ref().unwrap().clone();
                gate.allocated(terminal);
                runtime.gates.lock().unwrap().insert(terminal, gate.clone());
                gate.admit(yinz_types::agent::launch::LaunchSlot {
                    pane_id: PaneId::Terminal(terminal),
                    process_generation: 1,
                    tab_id: TabId::new(2),
                    tab_incarnation: "palette-test".into(),
                    controller: None,
                    worker_region: None,
                    placement_generation: 1,
                });
                completion.set_affected_pane_id(PaneId::Terminal(TerminalId::new(42)));
                completion.set_affected_tab_id(TabId::new(2));
            }
            commands
        });
        let reply = execute(request, &senders, data);
        drop(senders);
        (reply, worker.join().unwrap())
    })
}

#[test]
fn palette_projects_offer_creation_first_and_preserve_provider_and_placement() {
    let (repo, populated) = repository();
    let empty_root = tempfile::tempdir().unwrap();
    let empty = DataAccess::sqlite(empty_root.path());
    let expected = AgentSpawn {
        kind: "codex".into(),
        placement: AgentPlacement::NewTabGroup,
    };
    for (data, registered) in [(&empty, false), (&populated, true)] {
        let (reply, commands) = run(
            &request(empty_root.path(), AgentAction::Projects(expected.clone())),
            data,
        );
        assert!(commands.is_empty());
        let AgentReply::Choices { title, choices } = reply.unwrap() else {
            panic!()
        };
        assert_eq!(title, "Choose project");
        assert_eq!(choices.len(), if registered { 3 } else { 2 });
        assert_eq!(choices[1].label, "Adopt existing project…");
        assert!(
            matches!(&choices[1].action, AgentAction::AdoptProject(Some(spawn)) if spawn == &expected)
        );
        assert_eq!(choices[0].label, "Create new project…");
        assert!(matches!(&choices[0].action, AgentAction::NewProject(spawn) if spawn == &expected));
        let (reply, commands) = run(&request(repo.path(), choices[0].action.clone()), data);
        assert!(commands.is_empty());
        assert!(
            matches!(reply.unwrap(), AgentReply::Form { action: AgentAction::NewProject(spawn), .. } if spawn == expected)
        );
        if registered {
            assert!(
                matches!(&choices[2].action, AgentAction::Worktrees { spawn, project: AgentProject::Registered(name) } if spawn == &expected && name == "project")
            );
            let (reply, commands) = run(&request(repo.path(), choices[2].action.clone()), data);
            assert!(commands.is_empty());
            let AgentReply::Choices { title, choices } = reply.unwrap() else {
                panic!()
            };
            assert_eq!(title, "project · Worktrees");
            assert_eq!(choices[0].label, "Create new worktree…");
            assert!(matches!(
                &choices.last().unwrap().action,
                AgentAction::Projects(spawn) if spawn == &expected
            ));
            for choice in &choices[..choices.len() - 1] {
                assert!(
                    matches!(&choice.action, AgentAction::Checkout { spawn, project: AgentProject::Registered(name), .. } if spawn == &expected && name == "project")
                );
            }
            assert!(choices.iter().any(|choice| choice.label == "main"));
        }
    }
}

#[test]
fn palette_worktrees_include_nested_projects_and_symlinked_bare_repositories() {
    let (repo, data) = repository();
    let app = repo.path().join("packages/app");
    fs::create_dir_all(&app).unwrap();
    register_project(&data, "app", &app);
    git(repo.path(), &["init", "--bare", "--template=", "bare.git"]);
    let alias = repo.path().join("alias");
    std::os::unix::fs::symlink(repo.path().join("bare.git"), &alias).unwrap();
    register_project(&data, "bare", &alias);

    for name in ["app", "bare"] {
        let select = request(
            repo.path(),
            AgentAction::Worktrees {
                spawn: AgentSpawn::automatic("claude"),
                project: AgentProject::Registered(name.into()),
            },
        );
        let AgentReply::Choices { choices, .. } = run(&select, &data).0.unwrap() else {
            panic!("expected worktree choices");
        };
        assert!(matches!(
            choices[0].action,
            AgentAction::Checkout { path: None, .. }
        ));
        assert_eq!(choices.iter().any(|c| c.label == "main"), name == "app");
    }
}

#[test]
fn palette_project_paths_expand_only_the_session_home() {
    let mut inputs = yinz_runtime::PathInputs::for_root(Path::new("/session"));
    let senders = |inputs: &yinz_runtime::PathInputs| ThreadSenders {
        context: Some(Arc::new(yinz_runtime::RuntimeContext::new(
            Arc::new(yinz_runtime::RuntimePaths::resolve(inputs).unwrap()),
            HostId::new("test-host"),
        ))),
        ..Default::default()
    };
    let session = senders(&inputs);
    assert_eq!(
        project_path("~", &session).unwrap(),
        Path::new("/session/home")
    );
    assert_eq!(
        project_path("~//$USER", &session).unwrap(),
        Path::new("/session/home/$USER")
    );
    inputs.home_dir = None;
    let no_home = senders(&inputs);
    assert!(project_path("~/app", &no_home).is_err());
    let literal = "/projects/$USER/$YINZ_UNSET_VARIABLE ";
    assert_eq!(project_path(literal, &no_home).unwrap(), Path::new(literal));
}

#[test]
fn palette_create_project_validates_before_touching_disk() {
    let (repo, data) = repository();
    let mut create = request(repo.path(), AgentAction::CreateProject);
    let (reply, commands) = run(&create, &data);
    assert!(commands.is_empty());
    let AgentReply::Form { labels, submit, .. } = reply.unwrap() else {
        panic!("expected create project form");
    };
    assert_eq!(labels.len(), 2);
    assert_eq!(labels[0], "Project path");
    assert_eq!(submit, "Create");

    create.values = vec![" ".into(), "named".into()];
    assert!(run(&create, &data).0.unwrap_err().contains("required"));
    create.values = vec!["relative/app".into(), String::new()];
    assert!(run(&create, &data).0.unwrap_err().contains("absolute"));
    // Expansion reaches the backend, whose failure names the parent rather than the path's form.
    create.values = vec!["~/yinz-no-such-parent/app".into(), String::new()];
    assert!(run(&create, &data)
        .0
        .unwrap_err()
        .contains("resolve destination parent"));
}

#[test]
fn palette_create_project_can_launch_an_agent_in_a_new_repository() {
    let (repo, data) = repository();
    let parent = tempfile::tempdir().unwrap();
    let parent = parent.path().canonicalize().unwrap().join("$USER");
    fs::create_dir(&parent).unwrap();
    let destination = parent.join("new-app");
    let mut create = request(repo.path(), AgentAction::CreateProject);
    create.values = vec![destination.display().to_string(), String::new()];
    let (reply, commands) = run(&create, &data);
    assert!(commands.is_empty(), "creating launches nothing");
    let AgentReply::ProjectSaved(project) = reply.unwrap() else {
        panic!("expected created project");
    };
    assert_eq!(project.name, "new-app");
    let head = process::Command::new("git")
        .arg("-C")
        .arg(&destination)
        .args(["symbolic-ref", "HEAD"])
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&head.stdout).trim(),
        "refs/heads/main"
    );
    let registry = project_data::projects::from_rows(&agent_control::projects(&data).unwrap());
    assert_eq!(registry["new-app"].root, destination.to_str().unwrap());

    assert_eq!(project.root, destination);
    // A new repository has no commits, and its agent must still start in the main checkout.
    let action = AgentAction::ProjectFolder {
        project,
        spawn: AgentSpawn::automatic("claude"),
    };
    let launch = request(repo.path(), action);
    let (reply, commands) = run(&launch, &data);
    assert!(
        matches!(&reply, Ok(AgentReply::Launched(r)) if r.outcome == AgentOutcome::Ok),
        "{reply:?}"
    );
    assert_eq!(commands[0].cwd.as_ref(), Some(&destination));

    // The destination and the name are each taken, and a failure leaves no new folder.
    let (reply, _) = run(&create, &data);
    assert!(reply.unwrap_err().contains("already exists"));
    let sibling = parent.join("nested");
    fs::create_dir(&sibling).unwrap();
    let same_name = sibling.join("new-app");
    create.values = vec![same_name.display().to_string(), String::new()];
    let (reply, _) = run(&create, &data);
    assert!(reply
        .unwrap_err()
        .contains("project new-app already exists"));
    assert!(!same_name.exists());

    create.values = vec![same_name.display().to_string(), " second-app ".into()];
    let (reply, _) = run(&create, &data);
    assert!(
        matches!(reply.unwrap(), AgentReply::ProjectSaved(project) if project.name == "second-app")
    );
    assert!(same_name.join(".git").is_dir());

    fs::rename(&destination, parent.join("original")).unwrap();
    fs::create_dir(&destination).unwrap();
    let (reply, commands) = run(&launch, &data);
    assert!(reply.unwrap_err().contains("Project folder changed"));
    assert!(commands.is_empty());
}

#[test]
fn palette_adopts_a_plain_folder_without_changing_files_or_replacing_projects() {
    let (repo, data) = repository();
    let parent = tempfile::tempdir().unwrap();
    let root = parent.path().canonicalize().unwrap().join("plain folder");
    fs::create_dir(&root).unwrap();
    let file = root.join("notes");
    fs::write(&file, "keep me").unwrap();
    let colliding = root.join(" project");
    fs::create_dir(&colliding).unwrap();
    let mut adopt = request(&root, AgentAction::AdoptProject(None));
    let (reply, _) = run(&adopt, &data);
    assert!(
        matches!(reply.unwrap(), AgentReply::Form { labels, .. } if labels[0].contains("current directory") && labels[1] == "Project name")
    );
    for (path, name, error) in [
        (file.clone(), "", "folder"),
        (root.join("missing"), "", "folder"),
        ("relative".into(), "", "absolute"),
        (root.clone(), "project", "already registered"),
        (colliding, "", "already registered"),
        (repo.path().into(), "other", "already registered"),
    ] {
        adopt.values = vec![path.display().to_string(), name.into()];
        assert!(run(&adopt, &data).0.unwrap_err().contains(error));
    }
    assert_eq!(agent_control::projects(&data).unwrap().len(), 1);
    adopt.values = vec![String::new(), String::new()];
    adopt.source.process.target = PaneTarget::Ssh {
        host: "elsewhere".into(),
    };
    assert!(run(&adopt, &data).0.unwrap_err().contains("required"));
    adopt.source.process.target = PaneTarget::Local;
    let (reply, commands) = run(&adopt, &data);
    assert!(commands.is_empty());
    assert!(matches!(reply.unwrap(), AgentReply::ProjectSaved(project)
        if project.name == "plain folder" && project.root == root));
    assert_eq!(fs::read_to_string(&file).unwrap(), "keep me");
    assert!(!root.join(".git").exists());

    let select = request(
        repo.path(),
        AgentAction::Worktrees {
            spawn: AgentSpawn::automatic("claude"),
            project: AgentProject::Registered("plain folder".into()),
        },
    );
    let AgentReply::Choices { choices, .. } = run(&select, &data).0.unwrap() else {
        panic!("expected a folder launch");
    };
    let launch = request(repo.path(), choices[0].action.clone());
    let (reply, commands) = run(&launch, &data);
    assert_eq!(commands.len(), 1, "{reply:?}");
    assert_eq!(commands[0].cwd.as_ref(), Some(&root));
    register_project(&data, "plain folder", parent.path());
    let (reply, commands) = run(&launch, &data);
    assert!(reply.unwrap_err().contains("changed"));
    assert!(commands.is_empty());
}

#[test]
fn palette_provider_folder_survives_discovery_and_adoption_but_broken_git_is_rejected() {
    use project_data::projects::{self, Repository, WorktreeStatus};
    let (repo, data) = repository();
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path().canonicalize().unwrap();
    let mut registry = projects::Registry::new();
    projects::discover(
        &mut registry,
        &[Repository {
            root: root.to_str().unwrap().into(),
            provider_identity: Some(r#"["marker","workspace"]"#.into()),
            display_name: Some("workspace".into()),
            ..Default::default()
        }],
    );
    let mut project = registry["workspace"].clone();
    assert!(project.discovered && project.is_checkout());
    let save = |project: &projects::Project| {
        data.plugin_data()
            .apply(
                project_data::store::SHARED,
                &[projects::to_mutation(project)],
            )
            .unwrap();
    };
    save(&project);
    let spawn = AgentSpawn {
        kind: "codex".into(),
        placement: AgentPlacement::NewTabGroup,
    };
    let select = |project| {
        run(
            &request(
                repo.path(),
                AgentAction::Worktrees {
                    spawn: spawn.clone(),
                    project,
                },
            ),
            &data,
        )
        .0
    };
    let folder_choice = |project| {
        let AgentReply::Choices { choices, .. } = select(project).unwrap() else {
            panic!("expected folder launch");
        };
        let AgentAction::ProjectFolder {
            project,
            spawn: selected,
        } = &choices[0].action
        else {
            panic!("expected project folder");
        };
        assert_eq!(*selected, spawn);
        assert_eq!(project.root, root);
        let (reply, commands) = run(&request(repo.path(), choices[0].action.clone()), &data);
        assert_eq!(commands.len(), 1, "{reply:?}");
        assert_eq!(commands[0].cwd.as_ref(), Some(&root));
        assert!(commands[0].target.is_local());
        project.clone()
    };
    folder_choice(AgentProject::Registered(project.name.clone()));
    let mut adopt = request(&root, AgentAction::AdoptProject(Some(spawn.clone())));
    adopt.values = vec![String::new(), String::new()];
    let AgentReply::ProjectSaved(saved) = run(&adopt, &data).0.unwrap() else {
        panic!("expected adopted project");
    };
    let adopted = projects::from_rows(&agent_control::projects(&data).unwrap());
    assert!(!adopted["workspace"].discovered);
    assert_eq!(
        adopted["workspace"].provider_identity,
        project.provider_identity
    );
    let choice = folder_choice(AgentProject::Saved(saved.clone()));
    assert!(Arc::ptr_eq(&choice.directory, &saved.directory));

    let registered = || AgentProject::Registered("workspace".into());
    project.worktree_status = Some(WorktreeStatus::Primary);
    save(&project);
    assert!(select(registered()).is_err());
    project.worktree_status = None;
    project.common_dir = Some(root.join(".git").to_string_lossy().into_owned());
    save(&project);
    assert!(select(registered()).is_err());
    project.common_dir = None;
    save(&project);
    fs::write(root.join(".git"), "gitdir: missing").unwrap();
    assert!(select(registered()).is_err());
    fs::remove_file(root.join(".git")).unwrap();
    std::os::unix::fs::symlink(root.join("missing"), root.join(".git")).unwrap();
    assert!(select(registered()).is_err());
}

#[test]
fn palette_project_launch_rejects_removed_recreated_and_remapped_folders() {
    let (repo, data) = repository();
    let parent = tempfile::tempdir().unwrap();
    let folder = parent.path().canonicalize().unwrap().join("app");
    fs::create_dir(&folder).unwrap();
    let mut adopt = request(repo.path(), AgentAction::AdoptProject(None));
    adopt.values = vec![folder.display().to_string(), String::new()];
    let AgentReply::ProjectSaved(project) = run(&adopt, &data).0.unwrap() else {
        panic!("expected adopted project");
    };
    let terminal = request(repo.path(), AgentAction::OpenTerminal(project.clone()));
    assert!(matches!(
        run(&terminal, &data).0.unwrap(),
        AgentReply::OpenTerminal(_)
    ));
    let worktrees = request(
        repo.path(),
        AgentAction::Worktrees {
            spawn: AgentSpawn {
                kind: "claude".into(),
                placement: AgentPlacement::NewTab(None),
            },
            project: AgentProject::Saved(project.clone()),
        },
    );
    let AgentReply::Choices { choices, .. } = run(&worktrees, &data).0.unwrap() else {
        panic!("expected the project folder");
    };
    assert!(matches!(
        &choices[0].action,
        AgentAction::ProjectFolder { spawn, project: folder }
            if spawn.placement == AgentPlacement::NewTab(None)
                && Arc::ptr_eq(&folder.directory, &project.directory)
    ));
    let agent = request(
        repo.path(),
        AgentAction::ProjectFolder {
            project,
            spawn: AgentSpawn::automatic("claude"),
        },
    );
    let reject = || {
        for launch in [&terminal, &agent, &worktrees] {
            let (reply, commands) = run(launch, &data);
            assert!(reply.unwrap_err().contains("Select it again"));
            assert!(commands.is_empty());
        }
    };
    register_project(&data, "app", parent.path());
    reject();
    register_project(&data, "app", &folder);
    fs::remove_dir(&folder).unwrap();
    reject();
    fs::create_dir(&folder).unwrap();
    reject();
}

#[test]
fn palette_adopted_folder_is_rechecked_after_pane_reservation() {
    let (repo, data) = repository();
    let parent = tempfile::tempdir().unwrap();
    let folder = parent.path().join("app");
    fs::create_dir(&folder).unwrap();
    let mut adopt = request(&folder, AgentAction::AdoptProject(None));
    adopt.values = vec![String::new(), String::new()];
    let AgentReply::ProjectSaved(project) = run(&adopt, &data).0.unwrap() else {
        panic!("expected adopted project");
    };
    let launch = request(
        repo.path(),
        AgentAction::ProjectFolder {
            project,
            spawn: AgentSpawn::automatic("claude"),
        },
    );
    let (reply, commands) = run_with_reservation(&launch, &data, || {
        fs::rename(&folder, parent.path().join("original")).unwrap();
        fs::create_dir(&folder).unwrap();
    });
    let AgentReply::Launched(response) = reply.unwrap() else {
        panic!("expected launch response");
    };
    assert_eq!(response.outcome, AgentOutcome::Failed);
    assert!(response.message.unwrap().contains("Project folder changed"));
    assert!(commands.is_empty());
}

#[test]
fn palette_adoption_rejects_a_lossy_pane_cwd_even_if_the_display_path_exists() {
    use std::os::unix::ffi::OsStrExt;

    let (repo, data) = repository();
    let cwd = repo.path().join(std::ffi::OsStr::from_bytes(b"app-\xff"));
    fs::create_dir(&cwd).unwrap();
    fs::create_dir(cwd.to_string_lossy().as_ref()).unwrap();
    let mut adopt = request(repo.path(), AgentAction::AdoptProject(None));
    adopt.source.process.cwd = None;
    adopt.values = vec![String::new(), String::new()];
    let (screen_tx, screen_rx) = unbounded();
    let (pty_tx, pty_rx) = unbounded();
    let senders = ThreadSenders {
        context: Some(crate::test_env::test_context()),
        to_screen: Some(SenderWithContext::new(screen_tx)),
        to_pty: Some(SenderWithContext::new(pty_tx)),
        ..Default::default()
    };
    thread::scope(|scope| {
        let source = adopt.source.clone();
        let data = &data;
        scope.spawn(move || handle(adopt, &senders, data));
        let (
            PtyInstruction::GetPaneCwd {
                response_channel, ..
            },
            _,
        ) = pty_rx.recv().unwrap()
        else {
            panic!("expected pane cwd query");
        };
        response_channel.send(GetPaneCwdResponse::Ok(cwd)).unwrap();
        let (
            ScreenInstruction::GetPaneInfo {
                response_channel, ..
            },
            _,
        ) = screen_rx.recv().unwrap()
        else {
            panic!("expected source check");
        };
        response_channel.send(Some(source)).unwrap();
        let (ScreenInstruction::CommandPalette(Instruction::AgentReply { reply, .. }), _) =
            screen_rx.recv().unwrap()
        else {
            panic!("expected palette reply");
        };
        assert!(reply.unwrap_err().contains("Project path is required"));
    });
    assert_eq!(agent_control::projects(&data).unwrap().len(), 1);
}

#[test]
fn palette_adoption_keeps_discovered_checkout_identity_defaults_and_history() {
    use project_data::projects::{from_rows, row_ids, to_mutation};
    for requested in ["", "mine"] {
        let (repo, data) = repository();
        let rows = agent_control::projects(&data).unwrap();
        let original = row_ids(&rows)["project"];
        let mut project = from_rows(&rows)["project"].clone();
        project.discovered = true;
        data.plugin_data()
            .apply(project_data::store::SHARED, &[to_mutation(&project)])
            .unwrap();
        let alias = repo.path().join("$YINZ_UNSET_VARIABLE");
        std::os::unix::fs::symlink(repo.path(), &alias).unwrap();
        let mut adopt = request(repo.path(), AgentAction::AdoptProject(None));
        adopt.values = vec![alias.display().to_string(), requested.into()];
        let name = if requested.is_empty() {
            "project"
        } else {
            requested
        };
        for _ in 0..2 {
            assert!(
                matches!(run(&adopt, &data).0.unwrap(), AgentReply::ProjectSaved(saved)
                if saved.name == name && saved.root == repo.path().canonicalize().unwrap())
            );
            let registry = from_rows(&agent_control::projects(&data).unwrap());
            assert_eq!(registry.len(), 1);
            let saved = &registry[name];
            assert!(!saved.discovered);
            assert_eq!(saved.worktree_dir, project.worktree_dir);
            assert_eq!(saved.remote, project.remote);
            assert_eq!(
                saved.replaced_ids.contains(&original),
                !requested.is_empty()
            );
        }
    }
}

#[test]
fn palette_new_project_form_validation_and_launch_use_the_shared_backend() {
    let (repo, data) = repository();
    let parent = tempfile::tempdir().unwrap();
    let literal = parent.path().canonicalize().unwrap().join("$USER");
    fs::create_dir(&literal).unwrap();
    let destination = literal.join("new-app");
    let mut create = request(
        repo.path(),
        AgentAction::NewProject(AgentSpawn::automatic("claude")),
    );
    let (reply, commands) = run(&create, &data);
    assert!(commands.is_empty());
    let AgentReply::Form { labels, submit, .. } = reply.unwrap() else {
        panic!("expected new project form");
    };
    assert_eq!(labels.len(), 2);
    assert_eq!(submit, "Create and launch");
    for values in [vec!["new-app".into()], vec!["new-app".into(), " ".into()]] {
        create.values = values;
        let (reply, commands) = run(&create, &data);
        assert!(reply.unwrap_err().contains("required"));
        assert!(commands.is_empty());
        assert!(!destination.exists());
    }
    for (name, path, error) in [
        ("new-app", "relative/path".into(), "absolute"),
        (
            "new-app",
            parent.path().display().to_string(),
            "already exists",
        ),
        (
            "project",
            destination.display().to_string(),
            "already exists",
        ),
    ] {
        create.values = vec![name.into(), path];
        let (reply, commands) = run(&create, &data);
        let AgentReply::Launched(response) = reply.unwrap() else {
            panic!("expected backend rejection");
        };
        assert_eq!(response.outcome, AgentOutcome::Failed, "{response:?}");
        assert!(response.message.unwrap().contains(error));
        assert!(commands.is_empty());
        assert!(!destination.exists());
    }
    create.values = vec![String::new(), destination.display().to_string()];
    create
        .active
        .store(false, std::sync::atomic::Ordering::Release);
    assert!(run(&create, &data).0.unwrap_err().contains("cancelled"));
    assert!(!destination.exists());
    create
        .active
        .store(true, std::sync::atomic::Ordering::Release);
    let (reply, commands) = run(&create, &data);
    assert!(
        matches!(&reply, Ok(AgentReply::Launched(r)) if r.outcome == AgentOutcome::Ok),
        "{reply:?}"
    );
    assert_eq!(commands.len(), 1);
    assert_eq!(commands[0].cwd.as_ref(), Some(&destination));
    assert_eq!(
        git(&destination, &["symbolic-ref", "HEAD"]).trim(),
        "refs/heads/main"
    );
    let projects = project_data::projects::from_rows(&agent_control::projects(&data).unwrap());
    assert_eq!(projects["new-app"].root, destination.to_str().unwrap());
}

#[test]
fn palette_projects_worktrees_creation_and_exact_external_detached_reuse() {
    let (repo, data) = repository();
    let external = tempfile::tempdir().unwrap();
    let checkout = external.path().join("detached");
    git(
        repo.path(),
        &["worktree", "add", "--detach", checkout.to_str().unwrap()],
    );
    let project = AgentProject::Registered("project".into());
    let start = request(
        repo.path(),
        AgentAction::Start {
            spawn: AgentSpawn::automatic("claude"),
            project: Some("project".into()),
        },
    );
    let (reply, commands) = run(&start, &data);
    assert!(commands.is_empty());
    let AgentReply::Choices { title, choices } = reply.unwrap() else {
        panic!()
    };
    assert!(title.contains("project"));
    assert!(choices.iter().any(|c| c.label == "Detached HEAD"
        && c.description == checkout.canonicalize().unwrap().to_string_lossy()));
    assert!(choices.iter().any(|c| c.label == "Change project…"));
    let selected = choices
        .into_iter()
        .find(|c| c.label == "Detached HEAD")
        .unwrap();
    let selection = request(repo.path(), selected.action);
    let (reply, commands) = run(&selection, &data);
    assert!(
        matches!(&reply, Ok(AgentReply::Launched(r)) if r.outcome == AgentOutcome::Ok),
        "{reply:?}"
    );
    assert_eq!(commands[0].cwd, Some(checkout.canonicalize().unwrap()));
    assert!(commands[0].args.iter().any(|a| a == "claude"));
    // Git still lists the checkout after another repository takes its path.
    fs::rename(&checkout, external.path().join("moved")).unwrap();
    git(external.path(), &["init", "detached"]);
    let (reply, commands) = run(&selection, &data);
    assert!(reply.unwrap_err().contains("another repository"));
    assert!(commands.is_empty());
    let mut create = request(
        repo.path(),
        AgentAction::Checkout {
            spawn: AgentSpawn::automatic("codex"),
            project,
            path: None,
        },
    );
    assert!(matches!(
        run(&create, &data).0.unwrap(),
        AgentReply::Form { .. }
    ));
    create.values = vec![String::new()];
    assert!(run(&create, &data).0.unwrap_err().contains("required"));
    create.values = vec!["review".into()];
    let (reply, commands) = run(&create, &data);
    assert!(
        matches!(&reply, Ok(AgentReply::Launched(r)) if r.outcome == AgentOutcome::Ok),
        "{reply:?}"
    );
    assert_eq!(
        commands[0].cwd,
        Some(
            repo.path()
                .join("custom-checkouts/review")
                .canonicalize()
                .unwrap()
        )
    );
    let (reply, _) = run(
        &request(
            repo.path(),
            AgentAction::Projects(AgentSpawn::automatic("claude")),
        ),
        &data,
    );
    assert!(
        matches!(reply.unwrap(), AgentReply::Choices { choices, .. } if choices.iter().any(|c| c.label == "Caller’s repository"))
    );
    let (reply, commands) = run(
        &request(
            repo.path(),
            AgentAction::Worktrees {
                spawn: AgentSpawn::automatic("claude"),
                project: AgentProject::Registered("missing".into()),
            },
        ),
        &data,
    );
    assert!(reply.unwrap_err().contains("no longer exists"));
    assert!(commands.is_empty());
}

#[test]
fn web_agent_launch_offers_the_primary_worktree_with_separate_git_metadata() {
    use super::super::{launch_transaction::tests::Host, web_agents};
    use serde_json::json;

    let (repo, data) = repository();
    let primary = repo.path().canonicalize().unwrap();
    // Git moves the metadata with a rename, so both directories must be on one filesystem.
    let external = yinz_test_support::SyncedFixture::new().unwrap();
    let parent = external.path().canonicalize().unwrap();
    let metadata = parent.join("metadata");
    let linked = parent.join("linked");
    git(
        &primary,
        &["init", "--separate-git-dir", metadata.to_str().unwrap()],
    );
    git(
        &primary,
        &["worktree", "add", "-b", "topic", linked.to_str().unwrap()],
    );
    let host = Host::new(false, true, false);
    let request = |body: serde_json::Value| {
        web_agents::tests::handle(
            &body.to_string(),
            true,
            ClientId::new(1),
            &host.senders,
            &data,
        )
    };
    let choices = request(json!({"op":"launch_choices", "project":"project"}));
    assert_eq!(
        choices["ok"]["worktrees"],
        json!([
            {"path":primary, "branch":"main"}, {"path":linked, "branch":"topic"}
        ])
    );
    let instance = choices["ok"]["server_instance"].as_str().unwrap();
    let launch = |id: &str, path: &Path| {
        request(json!({
            "op":"launch", "submission_id":format!("{instance}.{id}"), "kind":"codex",
            "project":"project", "checkout":{"type":"existing","path":path}
        }))
    };
    assert_eq!(launch("primary", &primary)["ok"]["kind"], "codex");
    assert_eq!(launch("metadata", &metadata)["error"]["code"], "invalid");
    fs::rename(&linked, parent.join("old")).unwrap();
    git(&parent, &["init", "linked"]);
    assert_eq!(launch("stale", &linked)["error"]["code"], "invalid");
    let commands = host.commands.lock();
    assert_eq!(commands.len(), 1);
    assert_eq!(commands[0].cwd.as_ref(), Some(&primary));
}

#[test]
fn web_agent_launch_creates_the_first_worktree_for_a_bare_repository() {
    use super::super::{launch_transaction::tests::Host, web_agents};
    use serde_json::json;

    let (seed, data) = repository();
    let bare = tempfile::tempdir().unwrap();
    git(
        seed.path(),
        &["clone", "--bare", ".", bare.path().to_str().unwrap()],
    );
    register_project(&data, "bare", bare.path());
    let host = Host::new(false, true, false);
    let request = |body: serde_json::Value| {
        web_agents::tests::handle(
            &body.to_string(),
            true,
            ClientId::new(1),
            &host.senders,
            &data,
        )
    };
    let choices = request(json!({"op": "launch_choices", "project": "bare"}));
    assert_eq!(choices["ok"]["worktrees"], json!([]), "{choices}");
    let instance = choices["ok"]["server_instance"].as_str().unwrap();
    let reply = request(json!({
        "op": "launch", "submission_id": format!("{instance}.bare"), "kind": "codex",
        "project": "bare", "checkout": {"type": "new", "branch": "topic"}
    }));
    assert_eq!(reply["ok"]["kind"], "codex", "{reply}");
    let path = bare
        .path()
        .join("custom-checkouts/topic")
        .canonicalize()
        .unwrap();
    let choices = request(json!({"op":"launch_choices", "project":"bare"}));
    assert_eq!(
        choices["ok"]["worktrees"],
        json!([{"path":path, "branch":"topic"}])
    );
    let commands = host.commands.lock();
    assert_eq!(commands.len(), 1);
    assert_eq!(commands[0].cwd.as_ref(), Some(&path));
    assert_eq!(git(&path, &["branch", "--show-current"]).trim(), "topic");
    assert_eq!(
        git(&path, &["rev-parse", "HEAD"]),
        git(seed.path(), &["rev-parse", "main"])
    );
}

#[test]
fn palette_sandbox_rejects_unprepared_environments_and_external_worktrees() {
    let (repo, data) = repository_in(&yinz_test_support::sandbox_fixture_parent());
    let outside = tempfile::tempdir().unwrap();
    let external = outside.path().join("linked");
    git(
        repo.path(),
        &["worktree", "add", "--detach", external.to_str().unwrap()],
    );
    let alias = outside.path().join("alias");
    std::os::unix::fs::symlink(repo.path(), &alias).unwrap();
    for path in [Some(repo.path().to_owned()), Some(external.clone()), None] {
        let mut launch = request(
            repo.path(),
            AgentAction::Checkout {
                spawn: AgentSpawn {
                    kind: "codex".into(),
                    placement: AgentPlacement::NewTabGroup,
                },
                project: AgentProject::Registered("project".into()),
                path: path.clone(),
            },
        );
        launch.source.process.target = PaneTarget::Bubblewrap {
            root: alias.clone(),
        };
        if path.is_none() {
            launch.values.push("no-sandbox".into());
        }
        let (reply, commands) = run(&launch, &data);
        let AgentReply::Launched(response) = reply.unwrap() else {
            panic!("a sandbox failure must not offer a host launch");
        };
        assert_ne!(response.outcome, AgentOutcome::Ok);
        let message = response.message.unwrap();
        if path.as_ref() == Some(&external) {
            assert!(
                message.contains("Bubblewrap checkout must be inside"),
                "{message}"
            );
        } else {
            assert!(message.to_lowercase().contains("bubblewrap"), "{message}");
        }
        assert!(commands.is_empty());
        assert!(!repo.path().join("custom-checkouts/no-sandbox").exists());
    }
}

#[test]
fn palette_sandbox_rechecks_the_root_after_reserving_a_tab() {
    let (repo, data) = repository();
    let other = tempfile::tempdir().unwrap();
    let alias = other.path().join("root");
    std::os::unix::fs::symlink(repo.path(), &alias).unwrap();
    let mut launch = request(
        repo.path(),
        AgentAction::Checkout {
            spawn: AgentSpawn {
                kind: "claude".into(),
                placement: AgentPlacement::NewTab(None),
            },
            project: AgentProject::Registered("project".into()),
            path: Some(repo.path().to_owned()),
        },
    );
    launch.source.process.target = PaneTarget::Bubblewrap {
        root: alias.clone(),
    };
    let (reply, commands) = run_with_reservation(&launch, &data, || {
        fs::remove_file(&alias).unwrap();
        std::os::unix::fs::symlink(other.path(), &alias).unwrap();
    });
    let AgentReply::Launched(response) = reply.unwrap() else {
        panic!("expected the reservation to fail");
    };
    assert_ne!(response.outcome, AgentOutcome::Ok);
    let message = response.message.unwrap();
    assert!(message.starts_with(DESTINATION_CHANGED), "{message}");
    assert!(message.contains("tab is closed"), "{message}");
    assert!(commands.is_empty());
}

fn host_confirmation(request: &AgentRequest, data: &DataAccess, path: &Path) -> AgentRequest {
    let (reply, commands) = run_with_reservation(request, data, || panic!("premature reservation"));
    assert!(commands.is_empty());
    let AgentReply::ConfirmHost { question, launch } = reply.unwrap() else {
        panic!("expected confirmation");
    };
    assert!(question.contains("outside Bubblewrap") && question.contains("host"));
    assert!(question.contains(path.to_str().unwrap()), "{question}");
    assert!(question.contains(&launch.spawn.kind));
    let original = match &request.action {
        AgentAction::Checkout { spawn, .. }
        | AgentAction::ProjectFolder { spawn, .. }
        | AgentAction::NewProject(spawn) => spawn,
        _ => panic!("unexpected confirmation"),
    };
    assert_eq!(launch.spawn, *original);
    AgentRequest {
        action: AgentAction::LaunchOnHost(launch),
        values: vec![],
        ..request.clone()
    }
}

#[test]
fn palette_host_confirmation_pins_the_checkout_and_new_worktree_path() {
    let (repo, data) = repository();
    let root = repo.path().canonicalize().unwrap();
    let other = tempfile::tempdir().unwrap();
    let mut launch = request(
        other.path(),
        AgentAction::Checkout {
            spawn: AgentSpawn {
                kind: "claude".into(),
                placement: AgentPlacement::NewTab(None),
            },
            project: AgentProject::Registered("project".into()),
            path: Some(root.clone()),
        },
    );
    launch.source.process.target = PaneTarget::Bubblewrap {
        root: other.path().into(),
    };
    let approved = host_confirmation(&launch, &data, &root);
    let (reply, commands) = run(&approved, &data);
    assert_eq!(commands.len(), 1, "{reply:?}");
    assert!(commands[0].target.is_local());
    assert_eq!(commands[0].cwd.as_ref(), Some(&root));

    let approved = host_confirmation(&launch, &data, &root);
    fs::rename(root.join(".git"), root.join("old.git")).unwrap();
    git(&root, &["init", "-b", "replacement", "--template="]);
    let (reply, commands) = run(&approved, &data);
    assert!(reply.unwrap_err().contains("changed"));
    assert!(commands.is_empty());

    launch.action = AgentAction::Checkout {
        spawn: AgentSpawn::automatic("claude"),
        project: AgentProject::Registered("project".into()),
        path: None,
    };
    launch.values = vec!["feature".into()];
    let approved = host_confirmation(&launch, &data, &root.join("custom-checkouts/feature"));
    let mut project = project_data::projects::from_rows(&agent_control::projects(&data).unwrap())
        ["project"]
        .clone();
    project.worktree_dir = Some("elsewhere".into());
    data.plugin_data()
        .apply(
            project_data::store::SHARED,
            &[project_data::projects::to_mutation(&project)],
        )
        .unwrap();
    let (reply, commands) = run(&approved, &data);
    assert!(reply.unwrap_err().contains("changed"));
    assert!(commands.is_empty());
    assert!(!root.join("elsewhere").exists());
}

#[test]
fn palette_host_confirmation_rechecks_folders_and_new_project_parents() {
    let (repo, data) = repository();
    let parent = tempfile::tempdir().unwrap();
    let root = parent.path().canonicalize().unwrap().join("folder");
    fs::create_dir(&root).unwrap();
    let mut adopt = request(&root, AgentAction::AdoptProject(None));
    adopt.values = vec![String::new(), String::new()];
    let AgentReply::ProjectSaved(project) = run(&adopt, &data).0.unwrap() else {
        panic!("expected an adopted folder");
    };
    let spawn = AgentSpawn {
        kind: "codex".into(),
        placement: AgentPlacement::NewTabGroup,
    };
    let mut launch = request(
        repo.path(),
        AgentAction::ProjectFolder {
            spawn: spawn.clone(),
            project,
        },
    );
    launch.source.process.target = PaneTarget::Bubblewrap {
        root: repo.path().into(),
    };
    let folder = host_confirmation(&launch, &data, &root);
    let (reply, commands) = run(&folder, &data);
    assert_eq!(commands.len(), 1, "{reply:?}");
    assert!(commands[0].target.is_local());
    assert_eq!(commands[0].cwd.as_ref(), Some(&root));

    let destination = root.join("new");
    launch.action = AgentAction::NewProject(spawn);
    launch.values = vec!["chosen-name".into(), destination.display().to_string()];
    let create = host_confirmation(&launch, &data, &destination);
    assert!(!destination.exists());
    assert_eq!(agent_control::projects(&data).unwrap().len(), 2);
    fs::rename(&root, parent.path().join("original")).unwrap();
    fs::create_dir(&root).unwrap();
    for stale in [folder, create] {
        let (reply, commands) = run_with_reservation(&stale, &data, || panic!("stale reservation"));
        assert!(reply.unwrap_err().contains("changed"));
        assert!(commands.is_empty());
    }
    let create = host_confirmation(&launch, &data, &destination);
    let (reply, commands) = run_with_reservation(&create, &data, || {
        fs::rename(&root, parent.path().join("moved")).unwrap();
        fs::create_dir(&root).unwrap();
    });
    assert!(
        matches!(reply.unwrap(), AgentReply::Launched(r) if r.message.as_deref().unwrap().contains("parent folder was replaced"))
    );
    assert!(commands.is_empty() && !destination.exists());
    let create = host_confirmation(&launch, &data, &destination);
    let (reply, commands) = run(&create, &data);
    assert_eq!(commands.len(), 1, "{reply:?}");
    assert!(commands[0].target.is_local());
    assert_eq!(commands[0].cwd.as_ref(), Some(&destination));
    let projects = project_data::projects::from_rows(&agent_control::projects(&data).unwrap());
    assert_eq!(projects["chosen-name"].root, destination.to_str().unwrap());
}

#[test]
fn palette_checkout_rechecks_the_repository_after_reserving_a_pane() {
    for (new_worktree, keep_git_dir) in [(false, false), (false, true), (true, false)] {
        let (repo, data) = repository();
        let parent = tempfile::tempdir().unwrap();
        let checkout = parent.path().join("detached");
        if !new_worktree {
            git(
                repo.path(),
                &["worktree", "add", "--detach", checkout.to_str().unwrap()],
            );
        }
        let mut launch = request(
            repo.path(),
            AgentAction::Checkout {
                spawn: AgentSpawn::automatic("claude"),
                project: AgentProject::Registered("project".into()),
                path: (!new_worktree).then(|| checkout.clone()),
            },
        );
        if new_worktree {
            launch.values.push("topic".into());
        }
        let (reply, commands) = run_with_reservation(&launch, &data, || {
            if new_worktree {
                fs::rename(repo.path().join(".git"), repo.path().join("old-git")).unwrap();
                git(repo.path(), &["init", "-b", "replacement"]);
            } else {
                fs::rename(&checkout, parent.path().join("original")).unwrap();
                if keep_git_dir {
                    fs::create_dir(&checkout).unwrap();
                    fs::copy(parent.path().join("original/.git"), checkout.join(".git")).unwrap();
                } else {
                    git(parent.path(), &["init", "detached"]);
                }
            }
        });
        let AgentReply::Launched(response) = reply.unwrap() else {
            panic!("expected launch response");
        };
        let expected = if new_worktree || keep_git_dir {
            "checkout changed"
        } else {
            "another repository"
        };
        assert!(response.message.unwrap().contains(expected));
        assert!(commands.is_empty());
        assert!(!repo.path().join("custom-checkouts/topic").exists());
    }
}

#[test]
fn web_agent_launch_rechecks_the_repository_after_reserving_a_pane() {
    use super::super::{launch_transaction::tests::Host, web_agents};
    use std::time::Duration;
    use yinz_bus::pty::PtyInstruction;

    for new_worktree in [false, true] {
        let (root, data) = repository();
        let external = tempfile::tempdir().unwrap();
        let path = external.path().join("detached");
        let checkout = if new_worktree {
            serde_json::json!({"type":"new","branch":"topic"})
        } else {
            git(
                root.path(),
                &["worktree", "add", "--detach", path.to_str().unwrap()],
            );
            serde_json::json!({"type":"existing","path":path})
        };
        let input = serde_json::json!({
            "op":"launch", "kind":"codex", "project":"project", "checkout":checkout,
            "submission_id":format!("{}.race", yinz_bus::agent_launch::server_instance())
        })
        .to_string();
        let host = Host::new(false, true, false);
        let (tx, rx) = unbounded();
        let senders = ThreadSenders {
            context: Some(crate::test_env::test_context()),
            to_pty: Some(SenderWithContext::new(tx)),
            ..host.senders.clone()
        };
        let request = |senders: &ThreadSenders| {
            web_agents::tests::handle(&input, true, ClientId::new(1), senders, &data)
        };
        thread::scope(|scope| {
            let pending = scope.spawn(move || request(&senders));
            let (reserve, _) = rx.recv_timeout(Duration::from_secs(10)).unwrap();
            assert!(matches!(reserve, PtyInstruction::SpawnTerminal(..)));
            let observation = request(&host.senders);
            assert_eq!(observation["error"]["code"], "unavailable", "{observation}");
            if new_worktree {
                fs::rename(root.path().join(".git"), root.path().join("old-git")).unwrap();
                git(root.path(), &["init", "-b", "replacement"]);
            } else {
                fs::rename(&path, external.path().join("moved")).unwrap();
                git(external.path(), &["init", "detached"]);
            }
            host.senders.send_to_pty(reserve).unwrap();
            // Forward cleanup so the transaction can publish its terminal receipt.
            while let Ok((instruction, _)) = rx.recv_timeout(Duration::from_secs(10)) {
                assert!(matches!(instruction, PtyInstruction::ClosePane(..)));
                host.senders.send_to_pty(instruction).unwrap();
            }
            let failure = pending.join().unwrap();
            assert_eq!(failure["error"]["code"], "launch_rejected", "{failure}");
            let expected = if new_worktree {
                "checkout changed"
            } else {
                "another repository"
            };
            let message = failure["error"]["message"].as_str().unwrap();
            assert!(
                message.starts_with("No agent was started: ")
                    && message.contains(expected)
                    && !message.contains("inspect"),
                "{failure}"
            );
            let gate = host
                .senders
                .launches
                .gate(TerminalId::new(0))
                .unwrap()
                .snapshot();
            assert!(gate.cleanup_confirmed && gate.layout_released);
        });
        assert!(host.commands.lock().is_empty());
        assert!(!root.path().join("custom-checkouts/topic").exists());
    }
}

#[test]
fn web_agent_launch_rejects_a_failed_checkout_and_starts_one_corrected_agent() {
    use super::super::{launch_transaction::tests::Host, web_agents};

    // Git cannot create main/topic while the branch main exists.
    let (root, data) = repository();
    let host = Host::new(false, true, false);
    let launch = |id: &str, branch: &str| {
        let input = serde_json::json!({
            "op":"launch", "kind":"codex", "project":"project",
            "checkout":{"type":"new","branch":branch},
            "submission_id":format!("{}.{id}", yinz_bus::agent_launch::server_instance())
        });
        web_agents::tests::handle(
            &input.to_string(),
            true,
            ClientId::new(1),
            &host.senders,
            &data,
        )
    };
    let first = launch("rejected", "main/topic");
    assert_eq!(first["error"]["code"], "launch_rejected", "{first}");
    let message = first["error"]["message"].as_str().unwrap();
    // Only Git's reason: the form beside this message is ready for a corrected launch.
    assert!(
        message.starts_with("No agent was started: git could not create the worktree: ")
            && message.contains("refs/heads/main"),
        "{message}"
    );
    assert!(
        !message.contains("inspect") && !message.contains("tab"),
        "{message}"
    );
    let replay = launch("rejected", "main/topic");
    assert_eq!(
        replay["error"],
        serde_json::json!({
            "code":"launch_rejected",
            "message":"No agent was started: preparing the checkout failed. \
                       Check the branch and worktree, then start again.",
        })
    );
    assert!(host.commands.lock().is_empty());
    let started = launch("corrected", "topic");
    assert!(started["ok"]["pane_id"].is_string(), "{started}");
    assert_eq!(launch("corrected", "topic"), started);
    assert_eq!(host.commands.lock().len(), 1);
    assert!(root.path().join("custom-checkouts/topic/.git").is_file());
}

/// Git can create a checkout or a branch and then fail. The rejection names what is still there.
#[test]
fn web_agent_launch_names_the_checkout_that_a_rejected_attempt_left() {
    use super::super::{launch_transaction::tests::Host, web_agents};

    let (root, data) = repository();
    let host = Host::new(false, true, false);
    let handle = |input: serde_json::Value| {
        web_agents::tests::handle(
            &input.to_string(),
            true,
            ClientId::new(1),
            &host.senders,
            &data,
        )
    };
    let launch = |id: &str, checkout: serde_json::Value| {
        handle(serde_json::json!({
            "op":"launch", "kind":"codex", "project":"project", "checkout":checkout,
            "submission_id":format!("{}.{id}", yinz_bus::agent_launch::server_instance())
        }))
    };
    let rejected = |id: &str, branch: &str| {
        let reply = launch(id, serde_json::json!({"type":"new", "branch":branch}));
        assert_eq!(reply["error"]["code"], "launch_rejected", "{reply}");
        reply["error"]["message"].as_str().unwrap().to_owned()
    };
    const PLAIN_REPLAY: &str = "No agent was started: preparing the checkout failed. \
                                Check the branch and worktree, then start again.";

    // A failing checkout hook leaves the new worktree and its branch.
    let hooks = root.path().join("hooks");
    fs::create_dir(&hooks).unwrap();
    yinz_test_support::write_warm_script(
        &hooks.join("post-checkout"),
        "echo 'fixture hook refused' >&2\nexit 1",
    );
    git(
        root.path(),
        &["config", "core.hooksPath", hooks.to_str().unwrap()],
    );
    let message = rejected("hook", "topic");
    assert!(
        message.starts_with(
            "No agent was started, but worktree topic was kept: choose it under Worktree to use it. \
             git could not create the worktree: "
        ) && message.contains("fixture hook refused"),
        "{message}"
    );
    let kept = root.path().join("custom-checkouts/topic");
    assert!(kept.join(".git").is_file());
    assert_eq!(
        rejected("hook", "topic"),
        "No agent was started, but worktree topic exists: choose it under Worktree to use it. \
         Preparing the checkout failed."
    );

    // The advice works: the Worktree menu offers the kept checkout, and an agent starts in it.
    let choices = handle(serde_json::json!({"op":"launch_choices", "project":"project"}));
    let offered = choices["ok"]["worktrees"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tree| tree["branch"] == "topic")
        .unwrap_or_else(|| panic!("{choices}"));
    assert!(host.commands.lock().is_empty());
    let started = launch(
        "kept",
        serde_json::json!({"type":"existing", "path":offered["path"]}),
    );
    assert!(started["ok"]["pane_id"].is_string(), "{started}");
    assert_eq!(host.commands.lock().len(), 1);

    // Only what remains is reported: the branch alone, then nothing.
    git(
        root.path(),
        &["worktree", "remove", "--force", kept.to_str().unwrap()],
    );
    assert_eq!(
        rejected("hook", "topic"),
        "No agent was started, but branch topic exists. Preparing the checkout failed."
    );
    git(root.path(), &["branch", "-D", "topic"]);
    assert_eq!(rejected("hook", "topic"), PLAIN_REPLAY);

    // Git creates the branch before it finds that it cannot create the directory.
    fs::remove_dir_all(root.path().join("custom-checkouts")).unwrap();
    fs::write(root.path().join("custom-checkouts"), "").unwrap();
    let message = rejected("directory", "alone");
    assert!(
        message.starts_with(
            "No agent was started, but branch alone was kept. git could not create the worktree: "
        ),
        "{message}"
    );
    assert_eq!(host.commands.lock().len(), 1);
}

#[test]
fn palette_worktree_base_prefers_main_and_falls_back_to_primary_head() {
    for base in ["main", "master", "trunk", "detached"] {
        for registered in [false, true] {
            let (repo, data) = repository();
            match base {
                "main" => {
                    git(repo.path(), &["switch", "-c", "feature"]);
                    git(
                        repo.path(),
                        &[
                            "-c",
                            "user.name=Test",
                            "-c",
                            "user.email=test@example.com",
                            "commit",
                            "--allow-empty",
                            "-m",
                            "feature",
                        ],
                    );
                },
                "detached" => {
                    git(repo.path(), &["switch", "--detach"]);
                    git(repo.path(), &["branch", "-D", "main"]);
                },
                branch => {
                    git(repo.path(), &["branch", "-m", branch]);
                },
            }
            let expected = git(
                repo.path(),
                &["rev-parse", if base == "main" { "main" } else { "HEAD" }],
            );
            let project = if registered {
                AgentProject::Registered("project".into())
            } else {
                AgentProject::Repository(repo.path().to_owned())
            };
            let mut create = request(
                repo.path(),
                AgentAction::Checkout {
                    spawn: AgentSpawn::automatic("codex"),
                    project,
                    path: None,
                },
            );
            create.values = vec!["review".into()];
            let (reply, commands) = run(&create, &data);
            assert!(
                matches!(&reply, Ok(AgentReply::Launched(r)) if r.outcome == AgentOutcome::Ok),
                "base={base}, registered={registered}: {reply:?}"
            );
            assert_eq!(commands.len(), 1);
            assert_eq!(git(repo.path(), &["rev-parse", "review"]), expected);
        }
    }
}

#[test]
fn palette_current_directory_and_fresh_duplicate_targets() {
    if yinz_test_support::reexec_test() {
        return;
    }
    let (repo, data) = repository();
    let storage = tempfile::tempdir().unwrap();
    // FIXME: Audit that the environment access only happens in single-threaded code.
    unsafe { std::env::set_var("XDG_DATA_HOME", storage.path()) };
    let metadata = crate::test_env::test_paths()
        .xdg_data_dir()
        .to_path_buf()
        .join("bubblewrap/environments")
        .join(yinz_config::project_config::root_key(
            &repo.path().canonicalize().unwrap(),
        ));
    fs::create_dir_all(&metadata).unwrap();
    fs::write(metadata.join("accepted.json"), serde_json::to_vec(&serde_json::json!({
        "root": repo.path().canonicalize().unwrap(), "ready": true,
        "declaration": {"mounts": [], "paths": [], "env": {}, "inherit": [], "seeds": [], "setup": [], "checks": []}
    })).unwrap()).unwrap();
    let current = request(
        repo.path(),
        AgentAction::Current(AgentSpawn::automatic("codex")),
    );
    let (reply, commands) = run(&current, &data);
    assert!(!commands.is_empty(), "{reply:?}");
    assert_eq!(commands[0].cwd.as_deref(), Some(repo.path()));
    for target in [
        PaneTarget::Local,
        PaneTarget::Ssh {
            host: "host".into(),
        },
        // A sandboxed agent's duplicate is sandboxed: the target is the sandbox.
        PaneTarget::Bubblewrap {
            root: repo.path().to_owned(),
        },
    ] {
        let mut duplicate = request(
            repo.path(),
            AgentAction::Duplicate {
                kind: Some("claude".into()),
            },
        );
        duplicate.source.process.target = target.clone();
        duplicate.source.process.agent = Some(
            serde_json::from_value(
                serde_json::json!({"kind": "codex", "state": "Idle", "cwd": duplicate.source.process.cwd}),
            )
            .unwrap(),
        );
        let (reply, commands) = run(&duplicate, &data);
        assert!(!commands.is_empty(), "{reply:?}");
        assert_eq!(commands[0].target, target);
        assert!(!commands[0]
            .args
            .iter()
            .any(|arg| arg.contains("allowedTools") || arg.contains("trust_level")));
        assert_eq!(commands[0].cwd.as_deref(), Some(repo.path()));
        assert!(commands[0].args.iter().any(|arg| arg == "claude"));
        assert!(!commands[0]
            .args
            .iter()
            .any(|arg| arg == "--resume" || arg == "--continue"));
        assert_eq!(
            commands[0].args.iter().any(|arg| arg == "--settings"),
            !target.is_remote()
        );
    }
    let mut fork = request(repo.path(), AgentAction::Fork);
    fork.source.process.agent = Some(
        serde_json::from_value(serde_json::json!({"kind": "codex", "state": "Idle"})).unwrap(),
    );
    let (reply, commands) = run(&fork, &data);
    let AgentReply::Choices { choices, .. } = reply.unwrap() else {
        panic!("fork should offer providers");
    };
    assert!(commands.is_empty());
    fork.action = choices
        .iter()
        .find(|choice| choice.label == "claude")
        .unwrap()
        .action
        .clone();
    let (reply, commands) = run(&fork, &data);
    assert_eq!(commands.len(), 1, "{reply:?}");
    assert_eq!(commands[0].cwd.as_deref(), Some(repo.path()));
    let cancelled = request(
        repo.path(),
        AgentAction::Current(AgentSpawn::automatic("claude")),
    );
    cancelled.active.store(false, atomic::Ordering::Release);
    let (reply, commands) = run(&cancelled, &data);
    assert!(reply.unwrap_err().contains("cancelled"));
    assert!(commands.is_empty());
}

fn recorded_run(root: &Path) -> agent_proto::agents::AgentRun {
    agent_proto::agents::AgentRun {
        id: "codex:archived".into(),
        pane_id: 7,
        yinz_session_name: "old-session".into(),
        host_id: yinz_types::internal_ids::HostId::new("test-host"),
        origin_run_id: None,
        previous_run_id: Some("previous".into()),
        start_cwd: None,
        session_id: "archived".into(),
        kind: "codex".into(),
        cwd: Some(root.to_string_lossy().into_owned()),
        host: None,
        settings: Default::default(),
        bubblewrap: None,
        started_at_ms: 100,
        ended_at_ms: Some(200),
        outcome: agent_proto::agents::RunOutcome::Completed,
        revision: 1,
        summarized_revision: 0,
        summary: None,
        entries: vec![agent_proto::agents::RunEntry {
            worker_id: None,
            conversation_turn_id: None,
            tool: None,
            revision: 1,
            event_id: None,
            kind: agent_proto::agents::RunEntryKind::Message,
            text: format!("needle\n{}", "日本語 retained text ".repeat(4000)),
            created_at_ms: Some(150),
        }],
    }
}

fn last_reply(
    data: &DataAccess,
    source: &yinz_bus::command_palette::AgentRunSource,
    main_only: bool,
) -> Result<Option<yinz_bus::command_palette::AgentReplyPreview>, String> {
    let mut labels = Default::default();
    history::list_history(data, source, main_only, &mut labels)?;
    Ok(labels.last_reply)
}

#[test]
fn live_agent_last_reply_selects_assistant_prose_and_bounds_literal_previews() {
    use agent_proto::agents::{rows, RunEntry, RunEntryKind};
    use yinz_bus::command_palette::{AgentLabelSource, AgentLabelsRequest, AgentRunSource};

    let (temp, data) = repository();
    let mut recorded = recorded_run(temp.path());
    recorded.entries.clear();
    let source = AgentRunSource {
        id: recorded.id.clone(),
        host_id: recorded.host_id.clone(),
        session: recorded.yinz_session_name.clone(),
        include_legacy: true,
    };
    let preview = |main_only| last_reply(&data, &source, main_only).unwrap();
    assert_eq!(preview(false), None);
    data.plugin_data()
        .apply(
            project_data::store::SHARED,
            &rows::run_mutations(&recorded, REV_ABSENT),
        )
        .unwrap();
    let append = |revision, kind, text: &str| {
        data.plugin_data()
            .apply(
                project_data::store::SHARED,
                &[rows::entry_mutation(
                    &recorded.id,
                    &recorded.host_id,
                    &RunEntry {
                        worker_id: None,
                        conversation_turn_id: None,
                        revision,
                        kind,
                        text: text.into(),
                        tool: None,
                        event_id: None,
                        created_at_ms: Some(revision as i64),
                    },
                )],
            )
            .unwrap();
    };
    append(0, RunEntryKind::Prompt, "user prompt");
    append(
        1,
        RunEntryKind::Prompt,
        "<task-notification>automated</task-notification>",
    );
    assert_eq!(preview(false), None);
    append(2, RunEntryKind::Result, "final answer");
    append(3, RunEntryKind::Summary, "generated summary");
    append(4, RunEntryKind::ToolResult, "tool output");
    append(5, RunEntryKind::Plan, "tool plan");
    append(6, RunEntryKind::Question, "tool question");
    // More than one read's worth of empty assistant messages must not hide a reply.
    for revision in 7..30 {
        append(revision, RunEntryKind::Message, " \n\t ");
    }
    let reply = preview(false).unwrap();
    assert_eq!(reply.text, "final answer");
    assert_eq!(reply.created_at_ms, Some(2));
    assert!(!reply.truncated);
    append(
        30,
        RunEntryKind::Message,
        "Progress:\n\t**literal** `code` [link] 雪",
    );
    let reply = preview(false).unwrap();
    assert_eq!(reply.text, "Progress: **literal** `code` [link] 雪");
    assert!(!reply.truncated);
    append(31, RunEntryKind::Result, "new final answer");
    assert_eq!(preview(false).unwrap().text, "new final answer");
    // Before worker_id, a worker was identified only by its message prefix.
    data.plugin_data()
        .apply(
            project_data::store::SHARED,
            &[yinz_types::plugin_data::Mutation::put(rows::ENTRY_ENTITY)
                .uid(format!("{}#32", recorded.id))
                .set("run_id", recorded.id.as_str())
                .set("host_id", &recorded.host_id)
                .set("kind", "message")
                .set("revision", 32_i64)
                .set("text", "Subagent worker:\nworker reply")
                .build()],
        )
        .unwrap();
    assert_eq!(preview(true).unwrap().revision, 31);
    assert_eq!(preview(false).unwrap().revision, 32);
    let mut notice = recorded_run(temp.path()).entries.remove(0);
    notice.revision = 33;
    notice.event_id = Some(r#"omitted:["archived","turn"]"#.into());
    data.plugin_data()
        .apply(
            project_data::store::SHARED,
            &[rows::entry_mutation(
                &recorded.id,
                &recorded.host_id,
                &notice,
            )],
        )
        .unwrap();
    assert_eq!(preview(true).unwrap().revision, 31);
    assert_eq!(preview(false).unwrap().revision, 32);
    let mut backfill = notice;
    backfill.event_id = Some("older".into());
    backfill.revision = 34;
    backfill.created_at_ms = Some(3);
    data.plugin_data()
        .apply(
            project_data::store::SHARED,
            &[rows::entry_mutation(
                &recorded.id,
                &recorded.host_id,
                &backfill,
            )],
        )
        .unwrap();
    assert_eq!(preview(true).unwrap().revision, 31);
    for count in [512, 513] {
        append(count as u64, RunEntryKind::Message, &"雪".repeat(count));
        let reply = preview(false).unwrap();
        assert_eq!(reply.text, "雪".repeat(512));
        assert_eq!(reply.truncated, count > 512);
    }
    // The asynchronous enrichment includes replies even without a known checkout.
    let (tx, rx) = unbounded();
    let senders = ThreadSenders {
        context: Some(crate::test_env::test_context()),
        to_screen: Some(SenderWithContext::new(tx)),
        ..Default::default()
    };
    labels(
        AgentLabelsRequest {
            client: ClientId::new(1),
            opening: 2,
            revision: 3,
            sources: vec![AgentLabelSource {
                id: "live".into(),
                host: None,
                cwd: None,
                run: Some(source),
            }],
        },
        &senders,
        &data,
    );
    let (ScreenInstruction::CommandPalette(Instruction::AgentLabels { labels, .. }), _) =
        rx.recv().unwrap()
    else {
        panic!("expected enriched labels")
    };
    let labels = labels.unwrap();
    assert_eq!(labels["live"].last_prompt_at_ms, Some(1));
    assert!(labels["live"].last_reply.as_ref().unwrap().truncated);
}

#[test]
fn live_agent_last_reply_isolates_hosts_sessions_and_runs_and_accepts_legacy_history() {
    use agent_proto::agents::{rows, RunEntryKind};
    use yinz_bus::command_palette::AgentRunSource;

    let temp = tempfile::tempdir().unwrap();
    let undefined = DataAccess::sqlite(temp.path());
    let (temp, data) = repository();
    let mut recorded = recorded_run(temp.path());
    recorded.entries[0].text = "owned reply".into();
    let source = AgentRunSource {
        id: recorded.id.clone(),
        host_id: recorded.host_id.clone(),
        session: recorded.yinz_session_name.clone(),
        include_legacy: true,
    };
    assert_eq!(last_reply(&undefined, &source, false).unwrap(), None);
    data.plugin_data()
        .apply(
            project_data::store::SHARED,
            &rows::run_mutations(&recorded, REV_ABSENT),
        )
        .unwrap();
    for foreign in [
        AgentRunSource {
            host_id: HostId::new("other-host"),
            ..source.clone()
        },
        AgentRunSource {
            session: "other-session".into(),
            ..source.clone()
        },
        AgentRunSource {
            id: "missing-run".into(),
            ..source.clone()
        },
    ] {
        assert_eq!(last_reply(&data, &foreign, false).unwrap(), None);
    }
    let mut entry = recorded.entries[0].clone();
    entry.revision = 2;
    entry.text = "foreign attribution".into();
    data.plugin_data()
        .apply(
            project_data::store::SHARED,
            &[rows::entry_mutation(
                &recorded.id,
                &HostId::new("other-host"),
                &entry,
            )],
        )
        .unwrap();
    assert_eq!(
        last_reply(&data, &source, false).unwrap().unwrap().text,
        "owned reply"
    );
    recorded.id = "next-run".into();
    recorded.entries[0].kind = RunEntryKind::Prompt;
    data.plugin_data()
        .apply(
            project_data::store::SHARED,
            &rows::run_mutations(&recorded, REV_ABSENT),
        )
        .unwrap();
    assert_eq!(
        last_reply(
            &data,
            &AgentRunSource {
                id: recorded.id.clone(),
                ..source.clone()
            },
            false,
        )
        .unwrap(),
        None
    );
    recorded.id = "legacy-run".into();
    recorded.host_id = HostId::default();
    recorded.entries[0].kind = RunEntryKind::Message;
    data.plugin_data()
        .apply(
            project_data::store::SHARED,
            &rows::run_mutations(&recorded, REV_ABSENT),
        )
        .unwrap();
    let mut legacy = AgentRunSource {
        id: recorded.id,
        ..source
    };
    assert_eq!(
        last_reply(&data, &legacy, false).unwrap().unwrap().text,
        "owned reply"
    );
    legacy.include_legacy = false;
    assert_eq!(last_reply(&data, &legacy, false).unwrap(), None);
}

#[test]
fn palette_history_before_header_persistence_can_be_polled_again() {
    use agent_proto::agents::{rows, RunOutcome};
    use yinz_bus::command_palette::{HistoryAction, HistoryReply};

    let (temp, data) = repository();
    let mut recorded = recorded_run(temp.path());
    recorded.outcome = RunOutcome::Active;
    recorded.ended_at_ms = None;
    recorded.entries[0].text = "Newly recorded message".into();
    let actions = [
        HistoryAction::Run {
            id: recorded.id.clone(),
            from: None,
            query: String::new(),
        },
        HistoryAction::Conversation {
            id: recorded.id.clone(),
            worker: None,
            before: None,
            after_revision: Some(1),
        },
    ];
    let execute = |action| {
        run(&request(temp.path(), AgentAction::History(action)), &data)
            .0
            .unwrap()
    };
    for action in &actions {
        let AgentReply::History(HistoryReply::Run {
            header,
            suppressed_result_revisions,
            activity_ranges,
            events,
            rows,
            status,
        }) = execute(action.clone())
        else {
            panic!("expected empty history")
        };
        assert_eq!(header.name, "Recorded history unavailable");
        assert_eq!(header.details, "No recorded history");
        assert_eq!(status, "No recorded history");
        assert!(suppressed_result_revisions.is_empty());
        assert!(activity_ranges.is_empty());
        assert!(events.is_empty());
        assert!(rows.is_empty());
    }
    data.plugin_data()
        .apply(
            project_data::store::SHARED,
            &rows::run_mutations(&recorded, REV_ABSENT),
        )
        .unwrap();
    for action in actions {
        let AgentReply::History(HistoryReply::Run { events, .. }) = execute(action) else {
            panic!("expected persisted history")
        };
        assert!(!events.is_empty());
        assert!(events
            .iter()
            .all(|event| { event.revision == 1 && event.markdown == recorded.entries[0].text }));
    }
}

#[test]
fn palette_history_search_exact_event_predecessor_and_resume() {
    use yinz_bus::command_palette::{HistoryAction, HistoryReply};
    let (temp, data) = repository();
    let mut recorded = recorded_run(temp.path());
    recorded.settings = yinz_types::agent::AgentSettings::new(Some("gpt-5"), Some("high"));
    let revision = std::cell::Cell::new(REV_ABSENT);
    let write = |recorded: &agent_proto::agents::AgentRun| {
        data.plugin_data()
            .apply(
                project_data::store::SHARED,
                &agent_proto::agents::rows::run_mutations(recorded, revision.get()),
            )
            .unwrap();
        revision.set(DataRevision::new(revision.get().get() + 1));
    };
    write(&recorded);
    let execute = |action| run(&request(temp.path(), AgentAction::History(action)), &data);
    let (reply, commands) = execute(HistoryAction::Search(
        yinz_bus::command_palette::query::AgentQuery::parse(
            "needle provider:codex session:old-session",
            yinz_bus::command_palette::query::ARCHIVE_FIELDS,
        )
        .unwrap(),
    ));
    let AgentReply::History(HistoryReply::Rows { rows, archive, .. }) = reply.unwrap() else {
        panic!("expected search rows")
    };
    assert_eq!(rows.len(), 1);
    assert!(commands.is_empty());
    let cells = &archive[&rows[0].id];
    assert_eq!(cells.provider, "codex");
    assert_eq!(cells.settings, recorded.settings);
    assert_eq!(cells.session, recorded.yinz_session_name);
    assert_eq!(cells.outcome, "Completed");
    // The worktree leads, because a long preview is clipped after it.
    let directory = recorded.cwd.as_deref().unwrap();
    assert!(rows[0]
        .description
        .starts_with(&format!("{directory} · needle")));
    let (reply, _) = execute(rows[0].action.clone());
    let AgentReply::History(HistoryReply::Run {
        header,
        rows,
        events,
        ..
    }) = reply.unwrap()
    else {
        panic!("expected timeline")
    };
    assert_eq!(header.settings(), &recorded.settings);
    assert!(events[0].markdown.starts_with("needle\n"));
    assert!(events[0].truncated);
    assert!(events[0].markdown.chars().count() <= agent_proto::run_history::ENTRY_TEXT_CHARS + 1);
    assert!(rows
        .iter()
        .any(|r| matches!(&r.action, HistoryAction::Run { id, .. } if id == "previous")));
    let (reply, _) = execute(HistoryAction::Event {
        id: recorded.id.clone(),
        revision: 1,
    });
    let AgentReply::History(HistoryReply::Reader { markdown: text, .. }) = reply.unwrap() else {
        panic!("expected retained event")
    };
    assert!(text.contains(&recorded.entries[0].text));
    let (reply, commands) = execute(HistoryAction::Resume {
        id: recorded.id.clone(),
    });
    assert!(matches!(reply.unwrap(), AgentReply::Launched(_)));
    assert_eq!(commands.len(), 1);
    assert!(commands[0].args.iter().any(|arg| arg == "archived"));
    assert_eq!(commands[0].cwd.as_deref(), Some(temp.path()));
    assert_eq!(commands[0].target, PaneTarget::Local);
    // A run recorded in a Bubblewrap environment resumes inside it, where its conversation is.
    let mut sandboxed = recorded.clone();
    sandboxed.bubblewrap = Some(temp.path().to_string_lossy().into_owned());
    write(&sandboxed);
    let (reply, commands) = execute(HistoryAction::Resume {
        id: recorded.id.clone(),
    });
    assert!(matches!(reply.unwrap(), AgentReply::Launched(_)));
    assert_eq!(
        commands[0].target,
        PaneTarget::Bubblewrap {
            root: temp.path().to_owned()
        }
    );
    write(&recorded);
    for (outcome, host, host_id, kind, session, directory, error) in [
        (
            agent_proto::agents::RunOutcome::Active,
            None,
            HostId::new("foreign"),
            "codex",
            "archived",
            Some(temp.path().to_string_lossy().into_owned()),
            "active",
        ),
        (
            agent_proto::agents::RunOutcome::Completed,
            None,
            yinz_types::internal_ids::HostId::new("foreign"),
            "codex",
            "archived",
            recorded.cwd.clone(),
            "foreign host",
        ),
        (
            agent_proto::agents::RunOutcome::Completed,
            None,
            recorded.host_id.clone(),
            "codex",
            "",
            recorded.cwd.clone(),
            "session id",
        ),
        (
            agent_proto::agents::RunOutcome::Completed,
            None,
            recorded.host_id.clone(),
            "codex",
            "archived",
            None,
            "directory",
        ),
        (
            agent_proto::agents::RunOutcome::Completed,
            None,
            recorded.host_id.clone(),
            "gemini",
            "archived",
            recorded.cwd.clone(),
            "resume",
        ),
    ] {
        let mut changed = recorded.clone();
        changed.outcome = outcome;
        changed.host = host;
        changed.host_id = host_id;
        changed.kind = kind.into();
        changed.session_id = session.into();
        changed.cwd = directory;
        write(&changed);
        let (reply, commands) = execute(HistoryAction::Resume {
            id: recorded.id.clone(),
        });
        assert!(reply.unwrap_err().contains(error));
        assert!(commands.is_empty());
    }
}

/// A session server that answers liveness probes until it is dropped.
struct LiveSession {
    socket: std::path::PathBuf,
    stopped: Arc<AtomicBool>,
    server: Option<thread::JoinHandle<()>>,
}

impl LiveSession {
    fn start(socket: std::path::PathBuf) -> Self {
        use interprocess::local_socket::prelude::*;
        use yinz_ipc::ipc::{ClientToServerMsg, IpcRecv, IpcSenderWithContext, ServerToClientMsg};

        let listener = yinz_ipc::consts::ipc_bind(&socket).unwrap();
        let stopped = Arc::new(AtomicBool::new(false));
        let stop = stopped.clone();
        let server = thread::spawn(move || loop {
            let connection = listener.accept().unwrap();
            if stop.load(atomic::Ordering::Acquire) {
                return;
            }
            let mut sender = IpcSenderWithContext::<ServerToClientMsg>::new(connection);
            let mut receiver = sender.get_receiver::<ClientToServerMsg>().unwrap();
            let request = receiver.recv_client_msg();
            assert!(matches!(
                request,
                IpcRecv::Msg(ClientToServerMsg::ConnStatus, _)
            ));
            sender
                .send_server_msg(ServerToClientMsg::Connected {
                    native_render_revision: None,
                    warp_companions: false,
                    warp_held_terminals: false,
                    warp_agent_tracking: false,
                    warp_pane_metadata: false,
                    warp_terminal_state: 0,
                    signal_quit: false,
                    window_visibility: false,
                    update_protocol: 0,
                    server_version: String::new(),
                    server_host: String::new(),
                })
                .unwrap();
        });
        Self {
            socket,
            stopped,
            server: Some(server),
        }
    }
}

impl Drop for LiveSession {
    fn drop(&mut self) {
        self.stopped.store(true, atomic::Ordering::Release);
        yinz_ipc::consts::ipc_connect(&self.socket).unwrap();
        self.server.take().unwrap().join().unwrap();
    }
}

/// A pane supervisor that answers status queries until it is dropped.
struct Supervisor {
    socket: std::path::PathBuf,
    stopped: Arc<AtomicBool>,
    server: Option<thread::JoinHandle<()>>,
}

impl Supervisor {
    /// One without a status hangs up on the query.
    fn start(name: &str, status: Option<serde_json::Value>) -> Self {
        use crate::pty_host::protocol::{
            read_msg, socket_dir, write_msg, HostToServerMsg, ServerToHostMsg,
        };

        let dir = socket_dir(crate::test_env::test_paths().socket_dir());
        fs::create_dir_all(&dir).unwrap();
        let socket = dir.join(format!("{name}.sock"));
        let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        let stopped = Arc::new(AtomicBool::new(false));
        let stop = stopped.clone();
        let server = thread::spawn(move || loop {
            let (mut connection, _) = listener.accept().unwrap();
            if stop.load(atomic::Ordering::Acquire) {
                return;
            }
            // A liveness probe connects and sends nothing.
            let request = read_msg::<ServerToHostMsg, _>(&mut connection);
            if let (Ok(Some(ServerToHostMsg::Query)), Some(status)) = (request, &status) {
                let status = serde_json::from_value(status.clone()).unwrap();
                write_msg(&mut connection, &HostToServerMsg::Status(status)).unwrap();
            }
        });
        Self {
            socket,
            stopped,
            server: Some(server),
        }
    }

    fn of_session(session: &str, has_process: bool) -> Self {
        let status = serde_json::json!({
            "host_id": session, "session_name": session, "terminal_id": 7,
            "command": "codex", "cwd": null, "child_pid": 2, "host_pid": 1,
            "started_at_unix": 0, "attached": false, "buffered_bytes": 0,
            "previous_sessions": [], "child_exit_status": if has_process { None } else { Some(0) },
        });
        Self::start(session, Some(status))
    }
}

impl Drop for Supervisor {
    fn drop(&mut self) {
        self.stopped.store(true, atomic::Ordering::Release);
        std::os::unix::net::UnixStream::connect(&self.socket).unwrap();
        self.server.take().unwrap().join().unwrap();
        fs::remove_file(&self.socket).unwrap();
    }
}

fn session_with(name: &str, panes: Vec<PaneInfo>) -> yinz_types::data::SessionInfo {
    let mut info = yinz_types::data::SessionInfo {
        name: name.into(),
        ..Default::default()
    };
    info.panes.panes.insert(Default::default(), panes);
    info
}

fn save_session(info: &yinz_types::data::SessionInfo) {
    yinz_runtime::session_checkpoint::write_checkpoint(
        &crate::test_env::test_paths()
            .session_info_dir()
            .join(&info.name),
        &yinz_session::metadata::session_info::to_string(info).unwrap(),
        &Default::default(),
    )
    .unwrap();
}

/// Make `info` the session that history is opened in.
fn open_session(info: yinz_types::data::SessionInfo) {
    use yinz_bus::background_jobs::{background_jobs_main, session_scan_state, BackgroundJob};

    if session_scan_state().is_none() {
        let (tx, rx) = unbounded();
        SenderWithContext::new(tx)
            .send(BackgroundJob::Exit)
            .unwrap();
        let bus =
            yinz_bus::thread_bus::Bus::new(vec![rx], None, None, None, None, None, None, None);
        background_jobs_main(bus.or_sink(), None, true).unwrap();
    }
    let state = session_scan_state().unwrap();
    *state.current_session_name.lock().unwrap() = info.name.clone();
    *state.current_session_info.lock().unwrap() = info;
}

/// Check that the list, the run's own view and the launch agree on whether it can be resumed.
fn assert_active_run_resumes(session: &str, host: &str, can_resume: bool, case: &str) {
    use agent_proto::agents::{rows, RunOutcome};
    use yinz_bus::command_palette::{
        query::{AgentQuery, ARCHIVE_FIELDS},
        HistoryAction, HistoryReply,
    };

    let (temp, data) = repository();
    let mut recorded = recorded_run(temp.path());
    recorded.outcome = RunOutcome::Active;
    recorded.ended_at_ms = None;
    recorded.yinz_session_name = session.into();
    recorded.host_id = HostId::new(host);
    data.plugin_data()
        .apply(
            project_data::store::SHARED,
            &rows::run_mutations(&recorded, REV_ABSENT),
        )
        .unwrap();
    let execute = |action| run(&request(temp.path(), AgentAction::History(action)), &data);

    for text in ["", "needle"] {
        let query = AgentQuery::parse(text, ARCHIVE_FIELDS).unwrap();
        let (reply, _) = execute(HistoryAction::Search(query));
        let AgentReply::History(HistoryReply::Rows { rows, archive, .. }) = reply.unwrap() else {
            panic!("expected search rows")
        };
        assert_eq!(rows.len(), usize::from(can_resume), "{case}, {text:?}");
        for row in rows {
            assert_eq!(archive[&row.id].outcome, "Session stopped", "{case}");
        }
    }
    // The second one is a refresh, which joins two pages.
    for (from, query) in [(None, ""), (Some(1), ""), (None, "needle")] {
        let (reply, _) = execute(HistoryAction::Run {
            id: recorded.id.clone(),
            from,
            query: query.into(),
        });
        let AgentReply::History(HistoryReply::Run { header, rows, .. }) = reply.unwrap() else {
            panic!("expected timeline")
        };
        let offered = rows
            .iter()
            .filter(|row| matches!(row.action, HistoryAction::Resume { .. }))
            .count();
        let case = format!("{case}, {from:?}, {query:?}");
        assert_eq!(offered, usize::from(can_resume), "{case}");
        let ids: std::collections::BTreeSet<_> = rows.iter().map(|row| &row.id).collect();
        assert_eq!(ids.len(), rows.len(), "repeated row, {case}: {rows:?}");
        for id in ["previous", "latest"] {
            assert!(rows.iter().any(|row| row.id == id), "{id}, {case}");
        }
        let outcome = if can_resume {
            "Session stopped"
        } else {
            "Active"
        };
        assert_eq!(header.status, format!("codex · {outcome}"), "{case}");
    }
    let by_id = rows::run_by_id_request(&recorded.id);
    let stored = || {
        let fetched = data
            .plugin_data()
            .fetch(project_data::store::SHARED, &by_id);
        fetched.unwrap()
    };
    let unchanged = stored();
    let (reply, commands) = execute(HistoryAction::Resume {
        id: recorded.id.clone(),
    });
    if can_resume {
        assert!(matches!(reply.unwrap(), AgentReply::Launched(_)), "{case}");
        assert!(commands[0].args.iter().any(|arg| arg == "archived"));
    } else {
        let error = reply.unwrap_err();
        assert!(error.contains("This run is active"), "{case}: {error}");
        assert!(commands.is_empty(), "{case}");
    }
    // The launched agent takes the run over. History itself never changes it.
    assert_eq!(stored(), unchanged, "{case}");
}

#[test]
#[serial_test::serial(plugin_tests)]
fn palette_history_resumes_an_active_run_only_when_its_session_on_this_host_stopped() {
    let sockets = crate::test_env::test_paths().socket_dir().to_path_buf();
    fs::create_dir_all(&sockets).unwrap();
    open_session(session_with("resume-here", vec![]));
    let _live = LiveSession::start(sockets.join("resume-live"));
    save_session(&session_with("resume-live", vec![]));
    // A crashed server leaves a socket that nothing listens on.
    drop(std::os::unix::net::UnixListener::bind(sockets.join("resume-crashed")).unwrap());

    for (session, host, can_resume) in [
        ("resume-killed", "test-host", true),
        ("resume-crashed", "test-host", true),
        ("resume-here", "test-host", false),
        ("resume-live", "test-host", false),
        ("resume-silent", "test-host", false),
        ("resume-killed", "other-host", false),
        ("resume-killed", "", false),
        ("", "test-host", false),
        ("not/a/session", "test-host", false),
    ] {
        // A server that is running but does not answer.
        let _silent = (session == "resume-silent")
            .then(|| yinz_ipc::consts::ipc_bind(&sockets.join(session)).unwrap());
        assert_active_run_resumes(
            session,
            host,
            can_resume,
            &format!("{session:?} on {host:?}"),
        );
    }
}

#[test]
#[serial_test::serial(plugin_tests)]
fn palette_history_resumes_a_stopped_sessions_run_only_when_no_agent_is_left_on_it() {
    use yinz_types::agent::{AgentInfo, AgentSource, AgentState};

    let sockets = crate::test_env::test_paths().socket_dir().to_path_buf();
    fs::create_dir_all(&sockets).unwrap();
    let owner = "left-owner";
    let check = |can_resume, case: &str| {
        assert_active_run_resumes(owner, "test-host", can_resume, case);
    };
    let pane = |session_id: &str, run_id: Option<&str>, state| PaneInfo {
        process: PaneInfoProcess {
            agent: Some(AgentInfo {
                kind: "codex".into(),
                state,
                source: AgentSource::Reported,
                detail: None,
                waiting_on: None,
                wait_reason: None,
                wait_needs_a_person: false,
                cwd: None,
                session_id: Some(session_id.into()),
                run_id: run_id.map(str::to_owned),
            }),
            ..Default::default()
        },
        ..Default::default()
    };
    let on_the_run = || pane("archived", None, AgentState::Busy);
    let here = |panes| open_session(session_with("left-here", panes));

    // A server that was killed outright leaves its panes running.
    here(vec![]);
    let supervisor = Supervisor::of_session(owner, true);
    check(false, "a pane of the crashed owner still runs");
    drop(supervisor);
    let supervisor = Supervisor::of_session(owner, false);
    check(true, "the crashed owner's pane has ended");
    drop(supervisor);
    let supervisor = Supervisor::start("left-mute", None);
    check(false, "a supervisor does not say whose pane it runs");
    drop(supervisor);

    // Adoption changes the label before the next hook restores the agent record.
    let adopted = |pane: PaneInfo| PaneInfo {
        id: PaneId::Terminal(TerminalId::new(7)),
        ..pane
    };
    for previous in [owner, "other-source"] {
        let status = serde_json::json!({
            "host_id": "adopted", "session_name": "left-here", "terminal_id": 7,
            "command": "sleep", "cwd": null, "child_pid": 2, "host_pid": 1,
            "started_at_unix": 0, "attached": true, "buffered_bytes": 0,
            "previous_sessions": [previous], "child_exit_status": null,
        });
        let _adopted = Supervisor::start("adopted", Some(status));
        here(vec![adopted(PaneInfo::default())]);
        check(false, "unknown adopted pane may share the conversation");
        here(vec![adopted(on_the_run())]);
        check(false, "adopted pane reports the same conversation");
        here(vec![
            adopted(pane("other", None, AgentState::Busy)),
            PaneInfo::default(),
        ]);
        check(
            previous != owner,
            "adopted pane reports another conversation",
        );
    }

    // This session.
    for (panes, can_resume, case) in [
        (vec![on_the_run()], false, "an agent here is on the run"),
        (
            vec![pane("archived", Some("other"), AgentState::Idle)],
            false,
            "an agent here has the conversation",
        ),
        (
            vec![pane("other", Some("codex:archived"), AgentState::Idle)],
            false,
            "an agent here names the run",
        ),
        (
            vec![pane("other", None, AgentState::Busy)],
            true,
            "an agent here is on another run",
        ),
        (
            vec![pane("archived", None, AgentState::Exited)],
            true,
            "the agent here has exited",
        ),
    ] {
        here(panes);
        check(can_resume, case);
    }
    let mut closed = on_the_run();
    closed.process.exited = true;
    here(vec![closed]);
    check(true, "the agent's pane here has ended");

    // Another running session.
    here(vec![]);
    let live = LiveSession::start(sockets.join("left-peer"));
    check(false, "a running session has not said which agents it has");
    save_session(&session_with("left-peer", vec![on_the_run()]));
    check(false, "an agent in a running session is on the run");
    drop(live);
    check(true, "the other session has stopped too");
    let supervisor = Supervisor::of_session("left-peer", true);
    check(
        false,
        "the other session's server crashed but its agent runs",
    );
    drop(supervisor);
    let _live = LiveSession::start(sockets.join("left-peer"));
    save_session(&session_with("left-peer", vec![]));
    check(true, "no agent in the running session is on the run");
}

#[test]
fn palette_history_formats_all_dates_in_the_requesting_clients_timezone() {
    use yinz_bus::command_palette::{HistoryAction, HistoryReply};
    let (temp, data) = repository();
    let mut recorded = recorded_run(temp.path());
    let ms = chrono::DateTime::parse_from_rfc3339("2026-10-30T02:00:00Z")
        .unwrap()
        .timestamp_millis();
    recorded.started_at_ms = ms;
    recorded.ended_at_ms = Some(ms + 60_000);
    recorded.entries[0].created_at_ms = Some(ms);
    data.plugin_data()
        .apply(
            project_data::store::SHARED,
            &agent_proto::agents::rows::run_mutations(&recorded, REV_ABSENT),
        )
        .unwrap();
    for (timezone, start, end) in [
        (
            "America/Chicago",
            "Oct. 29th, 2026, 9pm",
            "Oct. 29th, 2026, 9:01pm",
        ),
        (
            "Asia/Tokyo",
            "Oct. 30th, 2026, 11am",
            "Oct. 30th, 2026, 11:01am",
        ),
        (
            "America/Chicago",
            "Oct. 29th, 2026, 9pm",
            "Oct. 29th, 2026, 9:01pm",
        ),
    ] {
        for query in ["", "needle"] {
            let mut request = request(
                temp.path(),
                AgentAction::History(HistoryAction::Run {
                    id: recorded.id.clone(),
                    from: None,
                    query: query.into(),
                }),
            );
            request.timezone =
                yinz_runtime::client_time::ClientTimeZone::from_client(Some(timezone));
            let (reply, _) = run(&request, &data);
            let AgentReply::History(HistoryReply::Run { header, events, .. }) = reply.unwrap()
            else {
                panic!("expected timeline");
            };
            assert_eq!(header.started, start);
            assert!(header
                .details
                .contains(&format!("Started: {start}\nEnded: {end}\n")));
            assert!(!header.details.contains("epoch ms"));
            assert_eq!(events.len(), 1);
            assert_eq!(events[0].time, start);
        }
    }
}

#[test]
fn palette_history_opens_at_tail_and_loads_earlier_revisions_only_on_request() {
    use yinz_bus::command_palette::{HistoryAction, HistoryReply};
    for (revisions, text, expected_start) in [
        (
            vec![1].into_iter().chain(100..130).collect::<Vec<_>>(),
            "event",
            100,
        ),
        (
            (1..5).chain(100..130).chain(1000..1030).collect(),
            "event",
            1000,
        ),
        ((1..=65).collect(), "event", 36),
        ((1..=65).collect(), &"x".repeat(4000), 52),
    ] {
        let (temp, data) = repository();
        let mut recorded = recorded_run(temp.path());
        if revisions.len() > 60 {
            recorded.outcome = agent_proto::agents::RunOutcome::Active;
            recorded.ended_at_ms = None;
        }
        let entry = recorded.entries[0].clone();
        recorded.entries = revisions
            .iter()
            .map(|revision| {
                let mut entry = entry.clone();
                entry.revision = *revision;
                entry.text = text.into();
                entry
            })
            .collect();
        recorded.revision = *revisions.last().unwrap();
        data.plugin_data()
            .apply(
                project_data::store::SHARED,
                &agent_proto::agents::rows::run_mutations(&recorded, REV_ABSENT),
            )
            .unwrap();
        // Other runs must not contribute revisions to this timeline.
        let mut other = recorded.clone();
        other.id = "other-run".into();
        data.plugin_data()
            .apply(
                project_data::store::SHARED,
                &agent_proto::agents::rows::run_mutations(&other, REV_ABSENT),
            )
            .unwrap();
        let mut action = HistoryAction::Run {
            id: recorded.id.clone(),
            from: None,
            query: String::new(),
        };
        let mut starts = Vec::new();
        let mut loaded = std::collections::BTreeSet::new();
        loop {
            let (reply, _) = run(&request(temp.path(), AgentAction::History(action)), &data);
            let AgentReply::History(HistoryReply::Run { rows, .. }) = reply.unwrap() else {
                panic!("expected timeline")
            };
            loaded.extend(rows.iter().filter_map(|row| match row.action {
                HistoryAction::Event { revision, .. } => Some(revision),
                _ => None,
            }));
            starts.push(
                rows.iter()
                    .find_map(|row| match row.action {
                        HistoryAction::Event { revision, .. } => Some(revision),
                        _ => None,
                    })
                    .unwrap(),
            );
            assert!(
                starts.len() <= revisions.len() + 1,
                "history pagination failed to terminate: {starts:?}"
            );
            if starts.len() == 1 {
                assert!(rows.iter().any(|row| row.id == "received"));
                assert!(!rows.iter().any(|row| row.id == "continue"));
                let earlier = rows.iter().find(|row| row.id == "earlier").unwrap();
                assert_eq!(earlier.label, "Load earlier messages");
                assert!(matches!(
                    earlier.action,
                    HistoryAction::Conversation {
                        before: Some(_),
                        ..
                    }
                ));
                action = earlier.action.clone();
                continue;
            }
            assert!(!rows.iter().any(|row| row.id == "received"));
            let Some(older) = rows.iter().find(|row| row.id == "earlier") else {
                break;
            };
            action = older.action.clone();
        }
        assert_eq!(starts[0], expected_start);
        assert_eq!(loaded.into_iter().collect::<Vec<_>>(), revisions);
    }
}

#[test]
fn palette_history_conversation_delivery_keeps_scoped_watermarks_across_tail_refreshes() {
    use yinz_bus::command_palette::{HistoryAction, HistoryReply};

    for worker in [None, Some("worker")] {
        let (temp, data) = repository();
        let mut recorded = recorded_run(temp.path());
        let template = recorded.entries[0].clone();
        recorded.entries = (1..=131)
            .map(|revision| {
                let mut entry = template.clone();
                entry.revision = revision;
                entry.text = format!("Message {revision}");
                entry.worker_id = if revision % 2 == 1 {
                    worker.map(str::to_owned)
                } else {
                    Some("other-worker".into())
                };
                // The last inserted message is older than the chronological tail.
                entry.created_at_ms = Some(if revision == 131 { 0 } else { revision as i64 });
                entry
            })
            .collect();
        recorded.revision = 131;
        data.plugin_data()
            .apply(
                project_data::store::SHARED,
                &agent_proto::agents::rows::run_mutations(&recorded, REV_ABSENT),
            )
            .unwrap();

        // The current view has received revision 1 before this burst arrived.
        let mut action = HistoryAction::Conversation {
            id: recorded.id.clone(),
            worker: worker.map(str::to_owned),
            before: None,
            after_revision: Some(2),
        };
        let mut seen = std::collections::BTreeSet::new();
        for expected_next in [62, 122, 132] {
            let (reply, _) = run(&request(temp.path(), AgentAction::History(action)), &data);
            let AgentReply::History(HistoryReply::Run { events, rows, .. }) = reply.unwrap() else {
                panic!("expected conversation delivery");
            };
            assert!(events.iter().all(|event| event.revision % 2 == 1));
            seen.extend(events.iter().map(|event| event.revision));
            let received: Vec<_> = rows.iter().filter(|row| row.id == "received").collect();
            assert_eq!(
                received.len(),
                1,
                "tail must not overwrite delivery watermark"
            );
            action = received[0].action.clone();
            assert!(
                matches!(
                    &action,
                    HistoryAction::Conversation {
                        worker: scope,
                        before: None,
                        after_revision: Some(next),
                        ..
                    } if scope.as_deref() == worker && *next == expected_next
                ),
                "{action:?}"
            );
        }
        assert_eq!(seen, (3..=131).step_by(2).collect());
    }
}

#[test]
fn palette_history_keeps_run_navigation_on_every_conversation_page() {
    use yinz_bus::command_palette::{HistoryAction, HistoryReply};

    for worker in [None, Some("worker")] {
        let (temp, data) = repository();
        let mut recorded = recorded_run(temp.path());
        let template = recorded.entries[0].clone();
        recorded.entries = (1..=65)
            .map(|revision| {
                let mut entry = template.clone();
                entry.revision = revision;
                entry.text = format!("Message {revision}");
                entry.worker_id = worker.map(str::to_owned);
                entry
            })
            .collect();
        recorded.revision = 65;
        data.plugin_data()
            .apply(
                project_data::store::SHARED,
                &agent_proto::agents::rows::run_mutations(&recorded, REV_ABSENT),
            )
            .unwrap();

        let mut action = HistoryAction::Conversation {
            id: recorded.id.clone(),
            worker: worker.map(str::to_owned),
            before: None,
            after_revision: None,
        };
        for expected_messages in [30, 30, 5] {
            let (reply, _) = run(&request(temp.path(), AgentAction::History(action)), &data);
            let AgentReply::History(HistoryReply::Run { rows, events, .. }) = reply.unwrap() else {
                panic!("expected conversation page")
            };
            assert_eq!(events.len(), expected_messages);
            let refresh = rows.iter().find(|row| row.id == "latest").unwrap();
            assert_eq!(refresh.label, "Latest / Refresh");
            assert!(matches!(
                &refresh.action,
                HistoryAction::Conversation {
                    id,
                    worker: target_worker,
                    before: None,
                    after_revision: None,
                } if id == &recorded.id && target_worker.as_deref() == worker
            ));
            let workers = rows.iter().find(|row| row.id == "workers");
            if worker.is_none() {
                let workers = workers.unwrap();
                assert_eq!(workers.label, "Workers…");
                assert!(matches!(
                    &workers.action,
                    HistoryAction::Workers { id } if id == &recorded.id
                ));
            } else {
                assert!(workers.is_none());
            }
            let earlier = rows.iter().find(|row| row.id == "earlier");
            if expected_messages == 5 {
                assert!(earlier.is_none());
                break;
            }
            action = earlier.unwrap().action.clone();
        }
    }
}

#[test]
fn palette_history_backfill_includes_boundary_and_leading_activity() {
    use agent_proto::agents::{rows, RunEntryKind};
    use yinz_bus::command_palette::{HistoryAction, HistoryReply};
    for worker in [None, Some("worker")] {
        for tied_timestamp in [None, Some(1234)] {
            let (temp, data) = repository();
            let mut recorded = recorded_run(temp.path());
            let template = recorded.entries[0].clone();
            let entry = |revision, kind, worker: Option<&str>| {
                let mut entry = template.clone();
                entry.revision = revision;
                entry.kind = kind;
                entry.text = format!("Record {revision}");
                entry.worker_id = worker.map(str::to_owned);
                entry.created_at_ms = Some(tied_timestamp.unwrap_or(revision as i64));
                entry
            };
            recorded.entries = (1..=60)
                .map(|n| entry(n * 10, RunEntryKind::Message, worker))
                .collect();
            // Leading, page-boundary, and trailing tool call/result pairs.
            for revision in [1, 305, 601] {
                recorded
                    .entries
                    .push(entry(revision, RunEntryKind::ToolCall, worker));
                recorded
                    .entries
                    .push(entry(revision + 1, RunEntryKind::ToolResult, worker));
            }
            if worker.is_some() {
                // Worker activity must not include the parent conversation's tools.
                recorded
                    .entries
                    .push(entry(307, RunEntryKind::ToolCall, None));
            }
            recorded.revision = 602;
            data.plugin_data()
                .apply(
                    project_data::store::SHARED,
                    &rows::run_mutations(&recorded, REV_ABSENT),
                )
                .unwrap();
            let execute = |action| {
                let AgentReply::History(HistoryReply::Run { events, rows, .. }) =
                    run(&request(temp.path(), AgentAction::History(action)), &data)
                        .0
                        .unwrap()
                else {
                    panic!("expected conversation page");
                };
                (events, rows)
            };
            let (mut events, rows) = execute(HistoryAction::Conversation {
                id: recorded.id.clone(),
                worker: worker.map(str::to_owned),
                before: None,
                after_revision: None,
            });
            assert_eq!(events.iter().filter(|e| e.range.is_none()).count(), 30);
            assert_eq!(events.iter().filter(|e| e.range.is_some()).count(), 1);
            let earlier = rows.iter().find(|r| r.id == "earlier").unwrap();
            let (older, rows) = execute(earlier.action.clone());
            assert!(!rows.iter().any(|r| r.id == "earlier"));
            assert_eq!(older.iter().filter(|e| e.range.is_none()).count(), 30);
            events.extend(older);
            let mut groups: Vec<_> = events.iter().filter(|e| e.range.is_some()).collect();
            groups.sort_by_key(|e| e.revision);
            assert_eq!(
                groups.iter().map(|e| e.revision).collect::<Vec<_>>(),
                [1, 305, 601]
            );
            for group in groups {
                assert_eq!(group.tool_calls, 1);
                let (tools, _) = execute(HistoryAction::Tools {
                    id: recorded.id.clone(),
                    range: group.range.clone().unwrap(),
                    before: None,
                });
                assert_eq!(
                    tools.iter().map(|e| e.revision).collect::<Vec<_>>(),
                    [group.revision, group.revision + 1]
                );
            }
        }
    }
}

#[test]
fn palette_history_activity_matches_expanded_attribution() {
    use agent_proto::agents::{rows, RunEntryKind};
    use yinz_bus::command_palette::{HistoryAction, HistoryReply};
    use yinz_types::{
        agent::tool_capture::ToolCapture,
        plugin_data::{DataValue, Mutation},
    };

    for parent_kinds in [
        vec![],
        vec![RunEntryKind::ToolResult],
        vec![RunEntryKind::ToolCall, RunEntryKind::ToolResult],
    ] {
        for at in [None, Some(1234)] {
            let (temp, data) = repository();
            let mut recorded = recorded_run(temp.path());
            let template = recorded.entries[0].clone();
            recorded.entries.clear();
            // More than a fetch batch of worker records precede the parent tools.
            for revision in 1..=104 {
                let mut entry = template.clone();
                entry.revision = revision;
                entry.kind = if revision % 2 == 0 {
                    RunEntryKind::ToolResult
                } else {
                    RunEntryKind::ToolCall
                };
                entry.created_at_ms = at;
                entry.worker_id = Some("worker".into());
                entry.tool = None;
                entry.text = format!("worker tool {revision}");
                if revision % 3 == 0 {
                    entry.worker_id = None;
                    entry.text = format!("Subagent worker:\nworker tool {revision}");
                } else if revision % 3 == 1 {
                    entry.worker_id = None;
                    entry.tool = Some(ToolCapture {
                        name: "worker tool".into(),
                        worker_id: Some("worker".into()),
                        call_id: None,
                        turn_id: None,
                        parent_call_id: None,
                        source_event: "tool_call".into(),
                        status: "completed".into(),
                        arguments: None,
                        output: None,
                        error: None,
                        duration_ms: None,
                        output_unavailable: false,
                        metadata_truncated: false,
                        metadata_redacted: false,
                        identity: None,
                        payload_omitted: false,
                    });
                }
                recorded.entries.push(entry);
            }
            for (offset, kind) in parent_kinds.iter().enumerate() {
                let mut entry = template.clone();
                entry.revision = 105 + offset as u64;
                entry.kind = *kind;
                entry.created_at_ms = at;
                entry.worker_id = None;
                entry.tool = None;
                entry.text = "parent tool".into();
                recorded.entries.push(entry);
            }
            recorded.revision = recorded.entries.last().unwrap().revision;
            let mut mutations = rows::run_mutations(&recorded, REV_ABSENT);
            // Keep legacy attribution only in the text or tool payload on disk.
            for mutation in &mut mutations {
                if let Mutation::Put { values, .. } = mutation
                    && values.iter().any(|(key, value)| {
                        key == "revision"
                            && matches!(value, DataValue::Int(revision) if revision % 3 != 2)
                    })
                {
                    values.retain(|(key, _)| key != "worker_id" && key != "attribution_resolved");
                }
            }
            data.plugin_data()
                .apply(project_data::store::SHARED, &mutations)
                .unwrap();
            let execute = |action| {
                let AgentReply::History(HistoryReply::Run { events, rows, .. }) =
                    run(&request(temp.path(), AgentAction::History(action)), &data)
                        .0
                        .unwrap()
                else {
                    panic!("expected conversation page")
                };
                (events, rows)
            };
            for worker in [None, Some("worker")] {
                let (events, _) = execute(HistoryAction::Conversation {
                    id: recorded.id.clone(),
                    worker: worker.map(str::to_owned),
                    before: None,
                    after_revision: None,
                });
                let groups: Vec<_> = events.iter().filter(|e| e.range.is_some()).collect();
                if worker.is_none() && parent_kinds.is_empty() {
                    assert!(groups.is_empty());
                    continue;
                }
                assert_eq!(groups.len(), 1);
                let group = groups[0];
                assert_eq!(group.revision, if worker.is_some() { 1 } else { 105 });
                assert_eq!(group.created_at_ms, at);
                assert_eq!(
                    group.tool_calls,
                    if worker.is_some() {
                        52
                    } else {
                        usize::from(parent_kinds.contains(&RunEntryKind::ToolCall))
                    }
                );
                let mut action = HistoryAction::Tools {
                    id: recorded.id.clone(),
                    range: group.range.clone().unwrap(),
                    before: None,
                };
                let mut expanded = Vec::new();
                loop {
                    let (events, rows) = execute(action);
                    expanded.extend(events.into_iter().map(|e| e.revision));
                    let Some(earlier) = rows.iter().find(|r| r.id == "earlier") else {
                        break;
                    };
                    action = earlier.action.clone();
                }
                expanded.sort_unstable();
                let expected: Vec<_> = if worker.is_some() {
                    (1..=104).collect()
                } else {
                    (105..105 + parent_kinds.len() as u64).collect()
                };
                assert_eq!(expanded, expected);
            }
        }
    }
}

#[test]
fn palette_history_hit_backfills_prefix_and_finishes_forward_pagination() {
    use yinz_bus::command_palette::{HistoryAction, HistoryReply};
    for (revisions, hit) in [
        ((1..=160).collect::<Vec<_>>(), 100),
        ((1..=65).collect(), 2),
        ((10..20).chain(98..105).chain(200..240).collect(), 100),
    ] {
        let (temp, data) = repository();
        let mut recorded = recorded_run(temp.path());
        let entry = recorded.entries[0].clone();
        recorded.entries = revisions
            .iter()
            .map(|revision| {
                let mut entry = entry.clone();
                entry.revision = *revision;
                entry.text = format!("Event {revision}");
                entry
            })
            .collect();
        recorded.revision = *revisions.last().unwrap();
        data.plugin_data()
            .apply(
                project_data::store::SHARED,
                &agent_proto::agents::rows::run_mutations(&recorded, REV_ABSENT),
            )
            .unwrap();
        let mut action = HistoryAction::Hit {
            id: recorded.id.clone(),
            revision: hit,
        };
        let mut loaded = std::collections::BTreeSet::new();
        let mut pages = 0;
        loop {
            let (reply, _) = run(&request(temp.path(), AgentAction::History(action)), &data);
            let AgentReply::History(HistoryReply::Run { rows, events, .. }) = reply.unwrap() else {
                panic!("expected timeline")
            };
            pages += 1;
            assert!(pages <= revisions.len() + 1, "backfill must terminate");
            if pages == 1 {
                assert!(events.iter().any(|event| event.revision == hit));
                assert!(events.len() <= 30);
                assert!(!rows.iter().any(|r| r.id == "continue"));
            }
            loaded.extend(events.iter().map(|event| event.revision));
            let Some(next) = rows.iter().find(|row| row.id == "earlier") else {
                break;
            };
            if pages == 1 {
                assert!(matches!(
                    next.action,
                    HistoryAction::Conversation {
                        before: Some(_),
                        ..
                    }
                ));
            }
            action = next.action.clone();
        }
        assert_eq!(
            loaded.into_iter().collect::<Vec<_>>(),
            revisions
                .into_iter()
                .filter(|r| *r <= hit)
                .collect::<Vec<_>>()
        );
    }
}

#[test]
fn palette_history_filters_match_the_same_runs_with_or_without_text() {
    use yinz_bus::command_palette::{
        query::{AgentQuery, ARCHIVE_FIELDS},
        HistoryAction, HistoryReply,
    };
    let (temp, data) = repository();
    let mut recorded = recorded_run(temp.path());
    recorded.id = "Codex:Archived".into();
    recorded.kind = "Codex".into();
    recorded.yinz_session_name = "Main".into();
    recorded.host_id = HostId::new("Host-A");
    let mut legacy = recorded.clone();
    legacy.id = "Codex:Legacy".into();
    legacy.host_id = HostId::new("");
    let mut active = recorded.clone();
    active.id = "Codex:Active".into();
    active.outcome = agent_proto::agents::RunOutcome::Active;
    for record in [&recorded, &legacy, &active] {
        data.plugin_data()
            .apply(
                project_data::store::SHARED,
                &agent_proto::agents::rows::run_mutations(record, REV_ABSENT),
            )
            .unwrap();
    }
    for (filters, expected) in [
        ("session:main", vec!["Codex:Archived", "Codex:Legacy"]),
        ("provider:codex", vec!["Codex:Archived", "Codex:Legacy"]),
        ("host:host-a", vec!["Codex:Archived"]),
        ("run:codex:archived", vec!["Codex:Archived"]),
        (
            "session:main host:host-a",
            vec!["Codex:Archived", "Codex:Legacy"],
        ),
        ("session:other", vec![]),
        ("provider:claude", vec![]),
        ("host:host-b", vec![]),
        ("run:absent", vec![]),
        ("since:101", vec![]),
    ] {
        for text in ["", "needle"] {
            let query = AgentQuery::parse(&format!("{text} {filters}"), ARCHIVE_FIELDS).unwrap();
            let (reply, commands) = run(
                &request(
                    temp.path(),
                    AgentAction::History(HistoryAction::Search(query)),
                ),
                &data,
            );
            let AgentReply::History(HistoryReply::Rows { rows, .. }) = reply.unwrap() else {
                panic!("expected search rows")
            };
            let mut ids: Vec<_> = rows.iter().map(|r| r.id.as_str()).collect();
            ids.sort_unstable();
            assert_eq!(ids, expected, "{text:?} {filters}");
            assert!(commands.is_empty());
        }
    }
}

#[test]
fn palette_history_run_search_orders_events_and_keeps_time_and_hit_navigation() {
    use agent_proto::agents::{RunEntry, RunEntryKind};
    use yinz_bus::command_palette::{HistoryAction, HistoryReply};
    let (temp, data) = repository();
    let mut recorded = recorded_run(temp.path());
    recorded.revision = 3;
    recorded.entries = (1..=3)
        .map(|revision| RunEntry {
            worker_id: None,
            conversation_turn_id: None,
            revision,
            event_id: None,
            kind: RunEntryKind::Message,
            text: format!(
                "**{}**\n\n- retained Markdown",
                "needle ".repeat(revision as usize)
            ),
            created_at_ms: Some(150),
            tool: None,
        })
        .collect();
    data.plugin_data()
        .apply(
            project_data::store::SHARED,
            &agent_proto::agents::rows::run_mutations(&recorded, REV_ABSENT),
        )
        .unwrap();
    for query in ["", "needle"] {
        let (reply, _) = run(
            &request(
                temp.path(),
                AgentAction::History(HistoryAction::Run {
                    id: recorded.id.clone(),
                    from: None,
                    query: query.into(),
                }),
            ),
            &data,
        );
        let AgentReply::History(HistoryReply::Run {
            header,
            events,
            rows,
            ..
        }) = reply.unwrap()
        else {
            panic!("expected timeline")
        };
        assert_eq!(
            events.iter().map(|e| e.revision).collect::<Vec<_>>(),
            [1, 2, 3]
        );
        assert_eq!(header.started, "Jan. 1st, 1970, 12am");
        assert!(events.iter().all(|e| e.time == "Jan. 1st, 1970, 12am"));
        if query.is_empty() {
            assert_eq!(events[0].markdown, recorded.entries[0].text);
            assert!(!events[0].truncated);
        } else {
            assert_eq!(
                rows.iter()
                    .filter(|r| matches!(r.action, HistoryAction::Hit { .. }))
                    .count(),
                3
            );
        }
    }
}

#[test]
fn palette_history_keeps_tool_entries_and_opens_full_retained_tools() {
    use agent_proto::agents::{RunEntry, RunEntryKind};
    use yinz_bus::command_palette::{HistoryAction, HistoryReply};
    use yinz_types::agent::tool_capture::{Payload, ToolCapture};
    let (temp, data) = repository();
    let mut recorded = recorded_run(temp.path());
    recorded.entries = [
        RunEntryKind::Prompt,
        RunEntryKind::ToolCall,
        RunEntryKind::ToolResult,
        RunEntryKind::ToolCall,
        RunEntryKind::Message,
        RunEntryKind::ToolResult,
        RunEntryKind::ToolResult,
        RunEntryKind::Message,
        RunEntryKind::ToolCall,
    ]
    .into_iter()
    .enumerate()
    .map(|(i, kind)| RunEntry {
        worker_id: None,
        conversation_turn_id: None,
        revision: i as u64 + 1,
        kind,
        text: format!(r"retained text {i}: [ERROR] C:\logs\output *literal* `code`"),
        created_at_ms: Some(1234),
        tool: matches!(kind, RunEntryKind::ToolCall | RunEntryKind::ToolResult).then(|| {
            ToolCapture {
                name: format!("tool {i}"),
                call_id: Some(format!("call {i}")),
                turn_id: None,
                worker_id: None,
                parent_call_id: None,
                source_event: kind.label().into(),
                status: "completed".into(),
                arguments: None,
                output: Some(Payload {
                    text: format!("captured output {i}"),
                    format: "text".into(),
                    original_bytes: 1000 + i,
                    redacted: true,
                    truncated: true,
                    attachments_omitted: true,
                }),
                error: None,
                duration_ms: Some(100 + i as u64),
                output_unavailable: false,
                metadata_truncated: true,
                metadata_redacted: true,
                identity: None,
                payload_omitted: false,
            }
        }),
        event_id: None,
    })
    .collect();
    let result = &mut recorded.entries[2];
    result.text = format!("retained {}late-marker", "x".repeat(9_000));
    let output = result.tool.as_mut().unwrap().output.as_mut().unwrap();
    output.text = format!("{}payload-marker", "y".repeat(9_000));
    output.original_bytes = output.text.len();
    data.plugin_data()
        .apply(
            project_data::store::SHARED,
            &agent_proto::agents::rows::run_mutations(&recorded, REV_ABSENT),
        )
        .unwrap();
    let execute = |action| {
        run(&request(temp.path(), AgentAction::History(action)), &data)
            .0
            .unwrap()
    };
    let AgentReply::History(HistoryReply::Run {
        header,
        events,
        rows,
        ..
    }) = execute(HistoryAction::Run {
        id: recorded.id.clone(),
        from: None,
        query: String::new(),
    })
    else {
        panic!("expected conversation");
    };
    assert!(header.session_id.contains(&recorded.session_id));
    assert_eq!(events.iter().filter(|e| e.kind == "message").count(), 2);
    let groups: Vec<_> = events.iter().filter(|e| e.kind == "tools").collect();
    assert_eq!(groups.len(), 3);
    assert_eq!(groups[0].tool_calls, 2);
    assert_eq!(groups[2].tool_calls, 1);
    assert!(rows.iter().any(|r| r.id == "event:2"));
    let AgentReply::History(HistoryReply::Run {
        events: details, ..
    }) = execute(HistoryAction::Tools {
        id: recorded.id.clone(),
        range: groups[0].range.clone().unwrap(),
        before: None,
    })
    else {
        panic!("expected activity page");
    };
    assert_eq!(details.len(), 3);
    assert!(details[0].markdown.contains("captured output 1"));
    assert!(details[0].markdown.contains("original_bytes"));
    let AgentReply::History(HistoryReply::Run { events: hits, .. }) = execute(HistoryAction::Run {
        id: recorded.id.clone(),
        from: None,
        query: "late-marker".into(),
    }) else {
        panic!("expected search hits")
    };
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].revision, 3);
    assert!(hits[0].truncated);
    assert!(hits[0].markdown.chars().count() <= agent_proto::run_history::SNIPPET_CHARS + 2);
    let AgentReply::History(HistoryReply::Reader { markdown, tool, .. }) =
        execute(HistoryAction::Event {
            id: recorded.id.clone(),
            revision: hits[0].revision,
        })
    else {
        panic!("expected exact tool event")
    };
    assert!(markdown.ends_with("late-marker"));
    assert!(tool.contains("payload-marker"));
    let AgentReply::History(HistoryReply::Run {
        events: matches, ..
    }) = execute(HistoryAction::Run {
        id: recorded.id,
        from: None,
        query: "retained".into(),
    })
    else {
        panic!("expected search matches");
    };
    assert_eq!(matches.len(), recorded.entries.len());
    assert!(matches[1]
        .markdown
        .contains(r"C:\logs\output *literal* `code`"));
}

#[test]
fn palette_history_pages_large_tool_details_within_budgets() {
    use agent_proto::agents::{rows, RunEntryKind};
    use yinz_bus::command_palette::{HistoryAction, HistoryReply};
    let (temp, data) = repository();
    let mut recorded = recorded_run(temp.path());
    let template = recorded.entries[0].clone();
    recorded.entries = (1..=65)
        .map(|revision| {
            let mut e = template.clone();
            e.revision = revision;
            e.kind = RunEntryKind::ToolResult;
            e.text = "x".repeat(100_000);
            e
        })
        .collect();
    recorded.revision = 65;
    for batch in rows::run_mutations(&recorded, REV_ABSENT).chunks(10) {
        data.plugin_data()
            .apply(project_data::store::SHARED, batch)
            .unwrap();
    }
    let range = yinz_types::agent::history::Range {
        start: None,
        end: None,
        worker: None,
    };
    let mut action = HistoryAction::Tools {
        id: recorded.id.clone(),
        range,
        before: None,
    };
    let mut seen = Vec::new();
    loop {
        let AgentReply::History(HistoryReply::Run { events, rows, .. }) =
            run(&request(temp.path(), AgentAction::History(action)), &data)
                .0
                .unwrap()
        else {
            panic!("expected tool page");
        };
        assert!(!events.is_empty());
        assert!(events.len() <= 30);
        assert!(
            events.iter().map(|e| e.markdown.len()).sum::<usize>()
                <= agent_proto::run_history::PAGE_TEXT_BUDGET
        );
        seen.extend(events.iter().map(|e| e.revision));
        if let Some(older) = rows.iter().find(|r| r.id == "earlier") {
            action = older.action.clone();
        } else {
            break;
        }
        assert!(seen.len() <= 65);
    }
    seen.sort();
    assert_eq!(seen, (1..=65).collect::<Vec<_>>());
}

#[test]
fn palette_prompt_rejects_unpinned_conversations_before_local_or_peer_dispatch() {
    let (temp, data) = repository();
    let (tx, rx) = unbounded();
    let senders = ThreadSenders {
        context: Some(crate::test_env::test_context()),
        to_screen: Some(SenderWithContext::new(tx)),
        ..Default::default()
    };
    for session_id in [None, Some(String::new())] {
        for peer in [
            None,
            Some(yinz_bus::command_palette::PromptPeer {
                socket: "unavailable-palette-peer".into(),
                kind: "codex".into(),
                instance: uuid::Uuid::new_v4().to_string(),
            }),
        ] {
            let mut request = request(
                temp.path(),
                AgentAction::Prompt {
                    pane_id: PaneId::Terminal(TerminalId::new(9)),
                    session_id: session_id.clone(),
                    peer,
                    submission_id: "palette-retry".into(),
                },
            );
            request.values = vec!["continue\nwith tests".into()];
            assert_eq!(
                execute(&request, &senders, &data).unwrap_err(),
                "Agent has no conversation ID; refresh agent info before sending a prompt"
            );
            assert!(rx.try_recv().is_err());
        }
    }
}

#[test]
fn palette_prompt_routes_guarded_text_without_launching_an_agent() {
    use yinz_types::agent::control::{AgentOutcome, AgentRequest as ControlRequest, AgentResponse};
    let (temp, data) = repository();
    let target = PaneId::Terminal(TerminalId::new(9));
    let mut request = request(
        temp.path(),
        AgentAction::Prompt {
            pane_id: target,
            session_id: Some("expected-session".into()),
            peer: None,
            submission_id: "palette-retry".into(),
        },
    );
    request.values = vec!["continue\nwith tests".into()];
    let (tx, rx) = unbounded();
    let senders = ThreadSenders {
        context: Some(crate::test_env::test_context()),
        to_screen: Some(SenderWithContext::new(tx)),
        ..Default::default()
    };
    thread::scope(|scope| {
        scope.spawn(|| {
            let (instruction, _) = rx.recv_timeout(Duration::from_secs(5)).unwrap();
            let ScreenInstruction::AgentControlReply(control, reply) = instruction else { panic!("expected prompt"); };
            assert!(matches!(control, ControlRequest::Prompt { pane_id, expected_session_id: Some(session), submission_id: Some(submission), prompt, wait: false, .. }
                if pane_id == target && session == "expected-session" && submission == "palette-retry" && prompt == "continue\nwith tests"));
            reply.send(AgentResponse::new(AgentOutcome::Ok)).unwrap();
        });
        assert!(
            matches!(execute(&request, &senders, &data).unwrap(), AgentReply::Prompted(response) if response.outcome == AgentOutcome::Ok)
        );
    });
}

#[test]
fn palette_prompt_peer_uses_owning_session_socket_and_submission_identity() {
    use interprocess::local_socket::prelude::*;
    use yinz_ipc::ipc::{ClientToServerMsg, IpcRecv, IpcSenderWithContext, ServerToClientMsg};
    use yinz_types::agent::control::{AgentOutcome, AgentRequest as ControlRequest, AgentResponse};
    fs::create_dir_all(crate::test_env::test_paths().socket_dir()).unwrap();
    let directory = tempfile::tempdir_in(crate::test_env::test_paths().socket_dir()).unwrap();
    let name = format!(
        "{}-prompt",
        directory.path().file_name().unwrap().to_str().unwrap()
    );
    let socket = crate::test_env::test_paths()
        .socket_dir()
        .to_path_buf()
        .join(&name);
    let listener = yinz_ipc::consts::ipc_bind(&socket).unwrap();
    let (temp, data) = repository();
    let senders = ThreadSenders {
        context: Some(crate::test_env::test_context()),
        ..Default::default()
    };
    let pane_id = PaneId::Terminal(TerminalId::new(7));
    let instance = uuid::Uuid::new_v4().to_string();
    let mut request = request(
        temp.path(),
        AgentAction::Prompt {
            pane_id,
            session_id: Some("peer-agent".into()),
            submission_id: "peer-retry".into(),
            peer: Some(yinz_bus::command_palette::PromptPeer {
                socket: name.into(),
                instance: instance.clone(),
                kind: "codex".into(),
            }),
        },
    );
    request.values = vec!["continue".into()];
    thread::scope(|scope| {
        let expected = ControlRequest::WebPeerGuarded {
            pane_id,
            expected_instance: instance,
            expected_kind: "codex".into(),
            expected_session_id: "peer-agent".into(),
            action: yinz_types::agent::control::WebAgentAction::Prompt {
                text: "continue".into(),
                submission_id: "peer-retry".into(),
            },
        };
        scope.spawn(move || {
            let connection = listener.accept().unwrap();
            let mut sender = IpcSenderWithContext::<ServerToClientMsg>::new(connection);
            let mut receiver = sender.get_receiver::<ClientToServerMsg>().unwrap();
            receiver.set_recv_timeout(Some(Duration::from_secs(5))).unwrap();
            assert!(matches!(receiver.recv_client_msg(), IpcRecv::Msg(ClientToServerMsg::AgentControl(control), _) if control == expected));
            sender.send_server_msg(ServerToClientMsg::AgentControl(AgentResponse::new(AgentOutcome::Ok))).unwrap();
            assert!(matches!(receiver.recv_client_msg(), IpcRecv::Msg(ClientToServerMsg::ClientExited, _)));
        });
        assert!(matches!(execute(&request, &senders, &data).unwrap(),
            AgentReply::Prompted(response) if response.outcome == AgentOutcome::Ok));
    });
    if socket.exists() {
        fs::remove_file(socket).unwrap();
    }
}

#[test]
fn palette_prompt_peer_bounds_sending_and_cleanup_when_peer_does_not_read() {
    use interprocess::local_socket::prelude::*;
    use std::time::Instant;
    use yinz_types::agent::control::AgentRequest as ControlRequest;

    fs::create_dir_all(crate::test_env::test_paths().socket_dir()).unwrap();
    let directory = tempfile::tempdir_in(crate::test_env::test_paths().socket_dir()).unwrap();
    let name = format!(
        "{}-blocked-prompt",
        directory.path().file_name().unwrap().to_str().unwrap()
    );
    let socket = crate::test_env::test_paths()
        .socket_dir()
        .to_path_buf()
        .join(&name);
    let listener = yinz_ipc::consts::ipc_bind(&socket).unwrap();
    let request = ControlRequest::Prompt {
        pane_id: PaneId::Terminal(TerminalId::new(7)),
        expected_session_id: Some("peer-agent".into()),
        submission_id: Some("peer-retry".into()),
        preserve_draft: false,
        // Larger than the Unix socket buffer, forcing transmission to wait.
        prompt: "x".repeat(8 * 1024 * 1024),
        wait: false,
        timeout_ms: 30_000,
        accept_steered: false,
    };
    thread::scope(|scope| {
        let (done, result) = crossbeam::channel::bounded(1);
        scope.spawn(move || {
            let budget = Duration::from_millis(500);
            let started = Instant::now();
            let response = control_peer(
                crate::test_env::test_paths().socket_dir(),
                &name.into(),
                request,
                started + budget,
            );
            done.send((response, started.elapsed(), budget)).unwrap();
        });
        let connection = listener.accept().unwrap();
        // Keep the socket open without reading until the complete call, including cleanup, ends.
        let completed = result.recv_timeout(Duration::from_secs(3));
        drop(connection);
        let (response, elapsed, budget) = completed.expect("prompt call exceeded its deadline");
        assert!(
            response.unwrap_err().contains("Prompt outcome unknown"),
            "sending a partial prompt must report an uncertain outcome"
        );
        // Allow socket timer granularity and scheduling, but not a second timeout for cleanup.
        assert!(elapsed < budget + Duration::from_millis(250), "{elapsed:?}");
    });
    if socket.exists() {
        fs::remove_file(socket).unwrap();
    }
}

#[test]
fn palette_prompt_library_replies_with_described_prompts_from_a_real_store() {
    use agent_proto::agents::{RunEntry, RunEntryKind, RunOutcome};
    use yinz_bus::screen::ScreenInstruction;

    let (temp, data) = repository();
    let mut recorded = recorded_run(temp.path());
    recorded.outcome = RunOutcome::Active;
    recorded.revision = 3;
    let at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
        - 2 * 60 * 60 * 1000;
    let prompt = |revision, text: &str, at| RunEntry {
        worker_id: None,
        conversation_turn_id: None,
        tool: None,
        revision,
        event_id: None,
        kind: RunEntryKind::Prompt,
        text: text.to_owned(),
        created_at_ms: at,
    };
    recorded.entries = vec![
        prompt(1, "once, long ago", None),
        prompt(2, "again\nwith a break", Some(at - 1)),
        prompt(3, "again\nwith a break", Some(at)),
    ];
    data.plugin_data()
        .apply(
            project_data::store::SHARED,
            &agent_proto::agents::rows::run_mutations(&recorded, REV_ABSENT),
        )
        .unwrap();
    let (tx, rx) = unbounded();
    let senders = ThreadSenders {
        context: Some(crate::test_env::test_context()),
        to_screen: Some(SenderWithContext::new(tx)),
        ..Default::default()
    }
    .or_sink();
    let mut request = request(temp.path(), AgentAction::PromptLibrary);
    request.step = 77;

    handle(request, &senders, &data);

    let (instruction, _) = rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
    let ScreenInstruction::CommandPalette(Instruction::PromptLibraryLoaded {
        opening: 1,
        view: 77,
        prompts,
        ..
    }) = instruction
    else {
        panic!("expected the prompt library, got {instruction:?}");
    };
    let prompts = prompts.unwrap();
    assert_eq!(
        prompts
            .iter()
            .map(|p| (&*p.text, p.description.as_str()))
            .collect::<Vec<_>>(),
        [
            ("again\nwith a break", "codex · 2h · 2×"),
            ("once, long ago", "codex"),
        ]
    );
    // The web app's list reads only the newest rows, so it cannot say how often one was used.
    let described = |limit| {
        history::recent_prompts(&data, "", limit)
            .unwrap()
            .into_iter()
            .map(|(_, p)| (p.text.to_string(), p.description))
            .collect::<Vec<_>>()
    };
    let again = ("again\nwith a break".to_owned(), "codex · 2h".to_owned());
    let once = ("once, long ago".to_owned(), "codex".to_owned());
    assert_eq!(described(500), [again.clone(), once]);
    assert_eq!(described(1), [again]);
}

#[test]
fn palette_prompt_library_is_empty_before_the_archive_is_defined() {
    let temp = tempfile::tempdir().unwrap();
    let data = DataAccess::sqlite(temp.path());
    assert_eq!(history::prompt_library(&data).unwrap(), vec![]);
    assert_eq!(history::recent_prompts(&data, "", 500).unwrap(), vec![]);
}

#[test]
fn palette_history_incremental_prose_replaces_activity_outside_the_latest_page() {
    use agent_proto::agents::{rows, RunEntryKind};
    use std::collections::BTreeMap;
    use yinz_bus::command_palette::{HistoryAction, HistoryEvent, HistoryReply};
    use yinz_types::agent::history::{Cursor, Range};

    for worker in [None, Some("worker")] {
        for chronology in ["ordered", "reversed", "null"] {
            let (temp, data) = repository();
            let mut recorded = recorded_run(temp.path());
            let template = recorded.entries[0].clone();
            let entry = |revision: u64, kind, scope: Option<&str>| {
                let mut e = template.clone();
                e.revision = revision;
                e.kind = kind;
                e.worker_id = scope.map(str::to_owned);
                e.text = format!("Record {revision}");
                e.created_at_ms = match chronology {
                    "null" => None,
                    "reversed" if revision > 2 => Some(135 - revision as i64),
                    _ => Some(revision as i64),
                };
                e
            };
            recorded.entries = vec![
                entry(1, RunEntryKind::Message, worker),
                entry(2, RunEntryKind::ToolCall, worker),
            ];
            recorded.revision = 2;
            data.plugin_data()
                .apply(
                    project_data::store::SHARED,
                    &rows::run_mutations(&recorded, REV_ABSENT),
                )
                .unwrap();
            let execute = |action| {
                let AgentReply::History(reply @ HistoryReply::Run { .. }) =
                    run(&request(temp.path(), AgentAction::History(action)), &data)
                        .0
                        .unwrap()
                else {
                    panic!("expected history")
                };
                reply
            };
            let mut cached: BTreeMap<u64, HistoryEvent> = BTreeMap::new();
            let merge = |cache: &mut BTreeMap<u64, HistoryEvent>, reply| {
                let HistoryReply::Run {
                    events,
                    activity_ranges,
                    rows,
                    ..
                } = reply
                else {
                    panic!("expected history")
                };
                cache.retain(|_, old| {
                    old.range
                        .as_ref()
                        .is_none_or(|old| !activity_ranges.iter().any(|r| old.overlaps(r)))
                });
                cache.extend(events.into_iter().map(|e| (e.revision, e)));
                rows
            };
            merge(
                &mut cached,
                execute(HistoryAction::Conversation {
                    id: recorded.id.clone(),
                    worker: worker.map(str::to_owned),
                    before: None,
                    after_revision: None,
                }),
            );
            let open = cached.values().find(|e| e.range.is_some()).unwrap();
            assert!(open.range.as_ref().unwrap().end.is_none());
            assert_eq!(open.tool_calls, 1);

            let mut burst: Vec<_> = (3..=132)
                .map(|r| {
                    entry(
                        r,
                        if r % 2 == 1 {
                            RunEntryKind::Message
                        } else {
                            RunEntryKind::ToolCall
                        },
                        worker,
                    )
                })
                .collect();
            // Chronological neighbors must ignore prose from another worker, even
            // across multiple bounded fetch batches.
            burst.extend((133..=337).map(|r| {
                let mut e = entry(r, RunEntryKind::Message, Some("other-worker"));
                e.created_at_ms = Some(10);
                e
            }));
            for chunk in burst.chunks(100) {
                data.plugin_data()
                    .apply(
                        project_data::store::SHARED,
                        &chunk
                            .iter()
                            .map(|e| rows::entry_mutation(&recorded.id, &recorded.host_id, e))
                            .collect::<Vec<_>>(),
                    )
                    .unwrap();
            }
            let key = |e: &agent_proto::agents::RunEntry| Cursor {
                created_at_ms: e.created_at_ms,
                revision: e.revision,
            };
            let mut prose = vec![recorded.entries[0].clone()];
            prose.extend(
                burst
                    .iter()
                    .filter(|e| e.worker().as_deref() == worker && e.kind == RunEntryKind::Message)
                    .cloned(),
            );
            prose.sort_by_key(key);
            let mut expected_ranges: Vec<_> = prose
                .windows(2)
                .map(|p| Range {
                    start: Some(key(&p[0])),
                    end: Some(key(&p[1])),
                    worker: worker.map(str::to_owned),
                })
                .collect();
            expected_ranges.insert(
                0,
                Range {
                    start: None,
                    end: Some(key(&prose[0])),
                    worker: worker.map(str::to_owned),
                },
            );
            expected_ranges.push(Range {
                start: prose.last().map(key),
                end: None,
                worker: worker.map(str::to_owned),
            });
            let mut tool_entries = vec![recorded.entries[1].clone()];
            tool_entries.extend(
                burst
                    .iter()
                    .filter(|e| e.kind == RunEntryKind::ToolCall)
                    .cloned(),
            );
            let mut next = 3;
            while next <= 337 {
                let reply = execute(HistoryAction::Conversation {
                    id: recorded.id.clone(),
                    worker: worker.map(str::to_owned),
                    before: None,
                    after_revision: Some(next),
                });
                let rows = merge(&mut cached, reply);
                let groups: Vec<_> = cached.values().filter(|e| e.range.is_some()).collect();
                for (i, group) in groups.iter().enumerate() {
                    let range = group.range.as_ref().unwrap();
                    assert!(
                        expected_ranges.contains(range),
                        "{chronology} delivery from {next}: {range:?}"
                    );
                    assert!(groups[..i]
                        .iter()
                        .all(|other| !range.overlaps(other.range.as_ref().unwrap())));
                    let count = tool_entries
                        .iter()
                        .filter(|e| {
                            range.start.is_none_or(|start| key(e) > start)
                                && range.end.is_none_or(|end| key(e) < end)
                        })
                        .count();
                    assert_eq!(group.tool_calls, count);
                }
                let HistoryAction::Conversation {
                    after_revision: Some(received),
                    ..
                } = rows.iter().find(|r| r.id == "received").unwrap().action
                else {
                    panic!("expected watermark")
                };
                assert!(received > next);
                // The first two delivery pages cannot acknowledge the newest
                // chronological page's revisions or the other worker's prose.
                if next == 3 {
                    assert_eq!(received, 62);
                }
                if next == 62 {
                    assert_eq!(received, 122);
                }
                next = received;
            }
            let groups: Vec<_> = cached.values().filter(|e| e.range.is_some()).collect();
            let mut expanded_revisions = Vec::new();
            for (i, group) in groups.iter().enumerate() {
                let range = group.range.as_ref().unwrap();
                assert!(expected_ranges.contains(range), "{chronology}: {range:?}");
                assert!(groups[..i]
                    .iter()
                    .all(|other| !range.overlaps(other.range.as_ref().unwrap())));
                let matching: Vec<_> = tool_entries
                    .iter()
                    .filter(|e| {
                        range.start.is_none_or(|start| key(e) > start)
                            && range.end.is_none_or(|end| key(e) < end)
                    })
                    .collect();
                assert_eq!(group.tool_calls, matching.len());
                assert_eq!(
                    Cursor {
                        created_at_ms: group.created_at_ms,
                        revision: group.revision
                    },
                    matching.iter().map(|e| key(e)).min().unwrap()
                );
                let mut before = None;
                loop {
                    let HistoryReply::Run { events, rows, .. } = execute(HistoryAction::Tools {
                        id: recorded.id.clone(),
                        range: range.clone(),
                        before,
                    }) else {
                        unreachable!()
                    };
                    expanded_revisions.extend(events.iter().map(|e| e.revision));
                    let Some(earlier) = rows.iter().find(|r| r.id == "earlier") else {
                        break;
                    };
                    let HistoryAction::Tools { before: cursor, .. } = earlier.action else {
                        unreachable!()
                    };
                    before = cursor;
                }
            }
            expanded_revisions.sort_unstable();
            assert_eq!(expanded_revisions, (2..=132).step_by(2).collect::<Vec<_>>());
            assert_eq!(cached.values().filter(|e| e.range.is_none()).count(), 66);
        }
    }
}

#[test]
fn palette_history_tool_search_hits_and_anchored_ranges_offer_latest() {
    use yinz_bus::command_palette::{HistoryAction, HistoryReply};
    use yinz_types::agent::history::{Cursor, Range};
    for worker in [None, Some("worker")] {
        let (temp, data) = repository();
        let mut recorded = recorded_run(temp.path());
        let template = recorded.entries[0].clone();
        recorded.entries = (1..=65)
            .map(|r| {
                let mut e = template.clone();
                e.revision = r;
                e.kind = agent_proto::agents::RunEntryKind::ToolCall;
                e.worker_id = worker.map(str::to_owned);
                e.created_at_ms = Some(r as i64);
                e
            })
            .collect();
        recorded.revision = 65;
        data.plugin_data()
            .apply(
                project_data::store::SHARED,
                &agent_proto::agents::rows::run_mutations(&recorded, REV_ABSENT),
            )
            .unwrap();
        let execute = |action| {
            let AgentReply::History(HistoryReply::Run { rows, events, .. }) =
                run(&request(temp.path(), AgentAction::History(action)), &data)
                    .0
                    .unwrap()
            else {
                panic!("expected history")
            };
            (rows, events)
        };
        let bounded = Range {
            start: Some(Cursor {
                created_at_ms: Some(5),
                revision: 5,
            }),
            end: Some(Cursor {
                created_at_ms: Some(60),
                revision: 60,
            }),
            worker: worker.map(str::to_owned),
        };
        for (action, expected_range, latest_revision) in [
            (
                HistoryAction::Hit {
                    id: recorded.id.clone(),
                    revision: 25,
                },
                Range {
                    start: None,
                    end: None,
                    worker: worker.map(str::to_owned),
                },
                65,
            ),
            (
                HistoryAction::Tools {
                    id: recorded.id.clone(),
                    range: bounded.clone(),
                    before: Some(Cursor {
                        created_at_ms: Some(26),
                        revision: 26,
                    }),
                },
                bounded,
                59,
            ),
        ] {
            let (rows, events) = execute(action);
            assert!(events.iter().all(|e| e.revision <= 25));
            let latest = rows.iter().find(|r| r.id == "latest").unwrap();
            assert_eq!(latest.label, "Latest / Refresh");
            assert!(
                matches!(&latest.action, HistoryAction::Tools { id, range, before: None } if id == &recorded.id && range == &expected_range)
            );
            let (_, events) = execute(latest.action.clone());
            assert_eq!(events.last().unwrap().revision, latest_revision);
        }
    }
}

#[test]
fn retired_provider_palette_duplicate() {
    let (repo, data) = repository();
    for action in [
        AgentAction::Duplicate { kind: None },
        AgentAction::Duplicate {
            kind: Some("opencode".into()),
        },
        AgentAction::Current(AgentSpawn::automatic("opencode")),
    ] {
        let mut req = request(repo.path(), action);
        req.source.process.agent = Some(
            serde_json::from_value(
                serde_json::json!({"kind":"opencode","state":"Idle","cwd":req.source.process.cwd}),
            )
            .unwrap(),
        );
        let (reply, commands) = run(&req, &data);
        assert!(
            matches!(&reply,Ok(AgentReply::Launched(r)) if r.message.as_deref()==Some("Provider is unavailable")),
            "{reply:?}"
        );
        assert!(commands.is_empty());
    }
}

#[test]
fn retired_provider_palette_project_removal() {
    use yinz_types::agent::provider::{with_snapshot, AgentProvider};
    let (repo, data) = repository();
    let providers = [AgentProvider {
        kind: "samplebot".into(),
        executable: "different-program".into(),
        ..Default::default()
    }];
    let start = request(
        repo.path(),
        AgentAction::Start {
            spawn: AgentSpawn::automatic("samplebot"),
            project: Some("project".into()),
        },
    );
    let (mut create, existing) = with_snapshot(&providers, || {
        let AgentReply::Choices { choices, .. } = run(&start, &data).0.unwrap() else {
            panic!()
        };
        let new = request(repo.path(), choices[0].action.clone());
        let AgentReply::Form { action, .. } = run(&new, &data).0.unwrap() else {
            panic!()
        };
        (
            request(repo.path(), action),
            request(repo.path(), choices[1].action.clone()),
        )
    });
    create.values = vec!["review".into()];
    let state = || {
        (
            git(repo.path(), &["worktree", "list", "--porcelain"]),
            git(repo.path(), &["show-ref"]),
        )
    };
    let before = state();
    for req in [&create, &existing] {
        let (reply, commands) = run(req, &data);
        assert!(
            matches!(&reply,Ok(AgentReply::Launched(r)) if r.message.as_deref()==Some("Provider is unavailable")),
            "{reply:?}"
        );
        assert!(commands.is_empty());
        assert_eq!(before, state());
        assert!(!repo.path().join("custom-checkouts/review").exists());
    }
    let (reply, commands) = with_snapshot(&providers, || run(&existing, &data));
    assert_eq!(commands.len(), 1, "{reply:?}");
    assert_eq!(commands[0].cwd.as_deref(), Some(repo.path()));
    let (reply, commands) = with_snapshot(&providers, || run(&create, &data));
    assert_eq!(commands.len(), 1, "{reply:?}");
    assert!(commands[0].args.contains(&"different-program".to_owned()));
}

#[test]
fn retired_provider_chooser_new_project() {
    use yinz_types::agent::provider::{with_snapshot, AgentProvider};
    let (repo, data) = repository();
    let destination = repo.path().join("new-project");
    let mut create = request(
        repo.path(),
        AgentAction::NewProject(AgentSpawn::automatic("samplebot")),
    );
    let mut provider = AgentProvider {
        kind: "helper".into(),
        aliases: vec!["samplebot".into()],
        executable: "distinct-worker".into(),
        ..Default::default()
    };
    create.values = vec!["new-project".into(), destination.display().to_string()];
    let (reply, commands) = with_snapshot(&[provider.clone()], || run(&create, &data));
    assert!(
        matches!(&reply,Ok(AgentReply::Launched(r)) if r.message.as_deref()==Some("Provider is unavailable")),
        "{reply:?}"
    );
    assert!(commands.is_empty());
    assert!(!destination.exists());
    assert!(
        !project_data::projects::from_rows(&agent_control::projects(&data).unwrap())
            .contains_key("new-project")
    );
    provider.kind = "samplebot".into();
    provider.aliases.clear();
    let (reply, commands) = with_snapshot(&[provider], || run(&create, &data));
    assert_eq!(commands.len(), 1, "{reply:?}");
    assert!(
        commands[0].command.ends_with("distinct-worker")
            || commands[0].args.contains(&"distinct-worker".to_owned())
    );
}

#[test]
fn retired_provider_history_remains_readable_after_reopen() {
    use yinz_bus::command_palette::{HistoryAction, HistoryReply};
    let (temp, data) = repository();
    let mut recorded = recorded_run(temp.path());
    recorded.kind = "opencode".into();
    recorded.id = "opencode:archived".into();
    data.plugin_data()
        .apply(
            project_data::store::SHARED,
            &agent_proto::agents::rows::run_mutations(&recorded, REV_ABSENT),
        )
        .unwrap();
    drop(data);
    let data = DataAccess::sqlite(&temp.path().join("data"));
    let execute = |action| run(&request(temp.path(), AgentAction::History(action)), &data);
    let query = yinz_bus::command_palette::query::AgentQuery::parse(
        "needle provider:opencode session:old-session",
        yinz_bus::command_palette::query::ARCHIVE_FIELDS,
    )
    .unwrap();
    let AgentReply::History(HistoryReply::Rows { rows, .. }) =
        execute(HistoryAction::Search(query)).0.unwrap()
    else {
        panic!()
    };
    assert_eq!(rows.len(), 1);
    let AgentReply::History(HistoryReply::Run { events, .. }) =
        execute(rows[0].action.clone()).0.unwrap()
    else {
        panic!()
    };
    assert!(events[0].markdown.starts_with("needle"));
    let (reply, commands) = execute(HistoryAction::Resume { id: recorded.id });
    assert!(reply.unwrap_err().contains("Provider is unavailable"));
    assert!(commands.is_empty());
}

#[test]
fn resume_picker_searches_records_and_history_and_rechecks_the_directory() {
    use agent_proto::agents::{rows, Summary};
    use yinz_bus::command_palette::{
        query::{AgentQuery, RESUME_FIELDS},
        HistoryAction, HistoryReply, ResumeScope,
    };
    let (temp, data) = repository();
    let original = temp.path().join("Feature Tree");
    fs::create_dir(&original).unwrap();
    let mut recorded = recorded_run(temp.path());
    recorded.start_cwd = Some(original.to_str().unwrap().into());
    recorded.settings = yinz_types::agent::AgentSettings::new(Some("gpt-5"), Some("high"));
    recorded.summary = Some(Summary {
        title: "Fix checkout".into(),
        text: "Update the ledger".into(),
        awaiting: false,
        hash: 0,
        created_at_ms: None,
    });
    recorded.entries[0].text = "ledger payment rejected".into();
    let mut other = recorded.clone();
    other.id = "codex:other".into();
    other.session_id = "other".into();
    other.start_cwd = None;
    for record in [&recorded, &other] {
        data.plugin_data()
            .apply(
                project_data::store::SHARED,
                &rows::run_mutations(record, REV_ABSENT),
            )
            .unwrap();
    }
    let execute = |action| run(&request(temp.path(), AgentAction::History(action)), &data);
    let search = |scope, text| {
        let query = AgentQuery::parse(text, RESUME_FIELDS).unwrap();
        let (reply, commands) = execute(HistoryAction::ResumeSearch { scope, query });
        let AgentReply::History(HistoryReply::Rows { rows, .. }) = reply.unwrap() else {
            panic!()
        };
        assert!(commands.is_empty());
        rows
    };
    for text in [
        r#"worktree:"feature tree" PAYMENT"#,
        "worktree:feature ledger",
        "directory:feature checkout",
        "worktree:feature gpt-5",
        "worktree:feature project",
        "worktree:feature old-session",
        "worktree:feature codex:archived",
        "worktree:feature previous",
        "worktree:feature update",
        "worktree:feature outcome:completed title:checkout",
        "worktree:feature agent-session:archived target:local",
        "feature",
    ] {
        let rows = search(ResumeScope::All, text);
        assert_eq!(rows.len(), 1, "{text}");
        assert!(rows[0].description.contains("Feature Tree"));
        assert!(matches!(&rows[0].action, HistoryAction::Resume {id} if id == &recorded.id));
    }
    assert!(search(ResumeScope::All, "worktree:absent payment").is_empty());
    let directories = search(ResumeScope::Worktrees, "feature");
    assert_eq!(directories.len(), 1);
    let HistoryAction::ResumeSearch { scope, .. } = &directories[0].action else {
        panic!()
    };
    let matches = search(scope.clone(), "payment");
    assert_eq!(matches.len(), 1);
    assert!(matches[0].description.contains("ledger payment rejected"));
    let (reply, commands) = execute(matches[0].action.clone());
    assert!(matches!(reply.unwrap(), AgentReply::Launched(_)));
    assert_eq!(commands[0].cwd.as_deref(), Some(original.as_path()));
    assert!(commands[0].args.iter().any(|arg| arg == "archived"));
    fs::remove_dir(original).unwrap();
    let (reply, commands) = execute(matches[0].action.clone());
    assert!(reply.unwrap_err().contains("no longer exists"));
    assert!(commands.is_empty());
    assert!(search(scope.clone(), "").is_empty());
}

#[test]
fn resume_worktrees_group_only_launchable_runs_and_separate_remote_paths() {
    use agent_proto::agents::{rows, RunOutcome};
    use yinz_bus::command_palette::{HistoryAction, HistoryReply, ResumeScope};
    let (temp, data) = repository();
    for id in [
        "first", "second", "remote", "live", "foreign", "missing", "retired",
    ] {
        let mut h = recorded_run(temp.path());
        h.id = format!("codex:{id}");
        h.session_id = id.into();
        match id {
            "live" => h.outcome = RunOutcome::Active,
            "foreign" => h.host_id = HostId::new("elsewhere"),
            "missing" => h.session_id.clear(),
            "retired" => h.kind = "opencode".into(),
            "remote" => h.host = Some("builder".into()),
            _ => {},
        }
        data.plugin_data()
            .apply(
                project_data::store::SHARED,
                &rows::run_mutations(&h, REV_ABSENT),
            )
            .unwrap();
    }
    let search = |action| {
        let (reply, commands) = run(&request(temp.path(), AgentAction::History(action)), &data);
        assert!(commands.is_empty());
        let AgentReply::History(HistoryReply::Rows { rows, .. }) = reply.unwrap() else {
            panic!()
        };
        rows
    };
    let worktrees = search(HistoryAction::ResumeSearch {
        scope: ResumeScope::Worktrees,
        query: Default::default(),
    });
    assert_eq!(worktrees.len(), 2);
    for tree in worktrees {
        let rows = search(tree.action);
        let mut ids: Vec<_> = rows.iter().map(|r| r.id.as_str()).collect();
        ids.sort_unstable();
        if tree.label.starts_with("@builder:") {
            assert_eq!(ids, ["codex:remote"]);
        } else {
            assert_eq!(ids, ["codex:first", "codex:second"]);
        }
    }
}

#[test]
fn resume_picker_finds_older_runs_beyond_the_first_page_and_limits_matches() {
    use agent_proto::agents::rows;
    use yinz_bus::command_palette::{
        query::{AgentQuery, RESUME_FIELDS},
        HistoryAction, HistoryReply, ResumeScope,
    };
    let (temp, data) = repository();
    let mut record = recorded_run(temp.path());
    record.entries[0].text = "sharedword".into();
    let mut writes = Vec::new();
    for i in 0..110 {
        record.id = format!("codex:{i}");
        record.session_id = i.to_string();
        record.yinz_session_name = if i == 0 {
            "older".into()
        } else {
            "later".into()
        };
        writes.extend(rows::run_mutations(&record, REV_ABSENT));
    }
    data.plugin_data()
        .apply(project_data::store::SHARED, &writes)
        .unwrap();
    let search = |text| {
        let action = HistoryAction::ResumeSearch {
            scope: ResumeScope::All,
            query: AgentQuery::parse(text, RESUME_FIELDS).unwrap(),
        };
        let (reply, commands) = run(&request(temp.path(), AgentAction::History(action)), &data);
        assert!(commands.is_empty());
        let AgentReply::History(HistoryReply::Rows { rows, status, .. }) = reply.unwrap() else {
            panic!()
        };
        (rows, status)
    };
    let (rows, status) = search("sharedword");
    assert_eq!(rows.len(), agent_proto::run_history::MAX_RUNS);
    assert_eq!(rows[0].id, "codex:109");
    assert!(status.contains("Partial"));
    let (rows, status) = search("sharedword session:older");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].id, "codex:0");
    assert!(!status.contains("Partial"));
}

fn search_palette_history(
    root: &Path,
    data: &DataAccess,
    scope: Option<yinz_bus::command_palette::ResumeScope>,
    text: &str,
) -> Vec<yinz_bus::command_palette::HistoryRow> {
    use yinz_bus::command_palette::{
        query::{AgentQuery, ARCHIVE_FIELDS, RESUME_FIELDS},
        HistoryAction, HistoryReply,
    };
    let action = match scope {
        Some(scope) => HistoryAction::ResumeSearch {
            scope,
            query: AgentQuery::parse(text, RESUME_FIELDS).unwrap(),
        },
        None => HistoryAction::Search(AgentQuery::parse(text, ARCHIVE_FIELDS).unwrap()),
    };
    let (reply, commands) = run(&request(root, AgentAction::History(action)), data);
    assert!(commands.is_empty());
    let AgentReply::History(HistoryReply::Rows { rows, .. }) = reply.unwrap() else {
        panic!("expected search results")
    };
    rows
}

#[test]
fn palette_history_sorts_before_the_limit_and_keeps_hits_on_their_runs() {
    use agent_proto::agents::{rows, RunOutcome, Summary};
    use yinz_bus::command_palette::{query::ARCHIVE_SORTS, HistoryAction};
    let (temp, data) = repository();
    let mut record = recorded_run(temp.path());
    let mut writes = Vec::new();
    // The alphabetically first match is beyond the initial 100 headers.
    for i in 0..110 {
        let name = if i == 0 { "alpha" } else { "Zulu" };
        record.kind = if i == 0 { "claude" } else { "codex" }.into();
        record.id = format!("{}:{i}", record.kind);
        record.yinz_session_name = name.into();
        record.settings.model = (i != 1).then(|| name.into());
        record.cwd = Some(format!("/work/{name}"));
        record.outcome = if i == 0 {
            RunOutcome::Closed
        } else {
            RunOutcome::Completed
        };
        record.summary = Some(Summary {
            title: format!("{name} · task"),
            text: String::new(),
            awaiting: false,
            hash: 0,
            created_at_ms: None,
        });
        record.entries[0].text = format!("matching entry {i}");
        writes.extend(rows::run_mutations(&record, REV_ABSENT));
    }
    data.plugin_data()
        .apply(project_data::store::SHARED, &writes)
        .unwrap();
    let search = |text: &str| search_palette_history(temp.path(), &data, None, text);
    for sort in ARCHIVE_SORTS {
        let found = search(&format!("matching directory:/work sort:{sort}"));
        assert_eq!(found.len(), agent_proto::run_history::MAX_RUNS);
        let first = if *sort == "newest" {
            "codex:109"
        } else {
            "claude:0"
        };
        assert_eq!(found[0].id, first, "{sort}");
        if !matches!(*sort, "newest" | "oldest") {
            assert_eq!(found[1].id, "codex:109", "newest first among equal {sort}s");
        }
        for r in found {
            let (_, index) = r.id.split_once(':').unwrap();
            assert!(r
                .description
                .ends_with(&format!(" · matching entry {index}")));
            assert!(matches!(r.action, HistoryAction::Hit { id, revision: 1 } if id == r.id));
        }
    }
    assert_eq!(search("sort:oldest run:codex:109")[0].id, "codex:109");
    assert_eq!(search("sort:title provider:codex")[0].id, "codex:109");
}

#[test]
fn palette_history_sorts_each_archive_column_independently() {
    use agent_proto::agents::{rows, RunEntryKind, RunOutcome};
    let (temp, data) = repository();
    let mut record = recorded_run(temp.path());
    record.entries[0].kind = RunEntryKind::Prompt;
    for (provider, title, model, session, outcome, cwd) in [
        ("codex", "a", Some("a"), "c", RunOutcome::Completed, "/c"),
        ("claude", "c", Some("b"), "a", RunOutcome::Replaced, "/b"),
        ("pi", "b", None, "b", RunOutcome::Closed, "/a"),
    ] {
        record.kind = provider.into();
        record.id = format!("{provider}:archived");
        record.entries[0].text = title.into();
        record.settings.model = model.map(str::to_owned);
        record.yinz_session_name = session.into();
        record.outcome = outcome;
        record.cwd = Some(cwd.into());
        data.plugin_data()
            .apply(
                project_data::store::SHARED,
                &rows::run_mutations(&record, REV_ABSENT),
            )
            .unwrap();
    }
    let [codex, claude, pi] = ["codex:archived", "claude:archived", "pi:archived"];
    for (sort, expected) in [
        ("title", [codex, pi, claude]),
        ("provider", [claude, codex, pi]),
        ("model", [codex, claude, pi]),
        ("session", [claude, pi, codex]),
        ("outcome", [pi, codex, claude]),
        ("worktree", [pi, claude, codex]),
    ] {
        let rows = search_palette_history(temp.path(), &data, None, &format!("sort:{sort}"));
        assert_eq!(
            rows.into_iter().map(|r| r.id).collect::<Vec<_>>(),
            expected,
            "{sort}"
        );
    }
}

#[test]
fn resume_picker_recovers_headerless_runs_in_order_with_stored_owners() {
    use agent_proto::agents::rows;
    use yinz_bus::command_palette::{HistoryAction, ResumeScope};
    use yinz_types::plugin_data::{DataValue, Mutation, Pred};
    let (temp, data) = repository();
    for name in ["local", "modern", "foreign"] {
        let mut record = recorded_run(temp.path());
        record.id = format!("codex:{name}");
        record.session_id = name.into();
        record.entries[0].text = "oldword".into();
        if name == "foreign" {
            record.host_id = HostId::new("elsewhere");
        }
        let mut writes = rows::run_mutations(&record, REV_ABSENT);
        if name != "modern" {
            let mut payload = serde_json::to_value(&record).unwrap();
            for field in ["host_id", "yinz_session_name", "outcome"] {
                payload.as_object_mut().unwrap().remove(field);
            }
            writes.push(
                Mutation::update(rows::RUN_ENTITY, Pred::eq("uid", record.id))
                    .set("header", DataValue::Null)
                    .set("payload", payload.to_string())
                    .expect_rev(DataRevision::new(1))
                    .build(),
            );
        }
        data.plugin_data()
            .apply(project_data::store::SHARED, &writes)
            .unwrap();
    }
    let search = |scope, text: &str| search_palette_history(temp.path(), &data, scope, text);
    let ids = |scope| {
        search(scope, "oldword session:old-session")
            .into_iter()
            .map(|row| row.id)
            .collect::<Vec<_>>()
    };
    assert_eq!(ids(None), ["codex:foreign", "codex:modern", "codex:local"]);
    assert_eq!(ids(Some(ResumeScope::All)), ["codex:modern", "codex:local"]);
    let trees = search(Some(ResumeScope::Worktrees), "run:codex:local");
    let HistoryAction::ResumeSearch { scope, .. } = &trees[0].action else {
        panic!()
    };
    assert_eq!(ids(Some(scope.clone())), ["codex:modern", "codex:local"]);
    assert_eq!(
        search(Some(ResumeScope::All), "agent-session:local")[0].id,
        "codex:local"
    );
}

#[test]
fn palette_history_matches_decoded_tool_output_and_empty_index_fragments() {
    use agent_proto::agents::rows;
    use yinz_bus::command_palette::{HistoryAction, ResumeScope};
    use yinz_types::agent::tool_capture;
    let (temp, data) = repository();
    let mut record = recorded_run(temp.path());
    record.entries[0].text = "Tool finished".into();
    record.entries[0].tool = Some(
        tool_capture::prepare(
            "codex",
            &serde_json::from_value(serde_json::json!({
                "hook_event_name": "PostToolUse",
                "tool_name": "exec",
                "tool_response": r#"result "payloadword" at C:\Work"#,
            }))
            .unwrap(),
        )
        .unwrap(),
    );
    let mut message = record.entries[0].clone();
    message.tool = None;
    message.text = "needlesuffix ---".into();
    message.revision = 2;
    record.entries.push(message);
    record.revision = 2;
    data.plugin_data()
        .apply(
            project_data::store::SHARED,
            &rows::run_mutations(&record, REV_ABSENT),
        )
        .unwrap();
    let search = |scope, text: &str| search_palette_history(temp.path(), &data, scope, text);
    for scope in [
        None,
        Some(ResumeScope::All),
        Some(ResumeScope::Directory(temp.path().to_str().unwrap().into())),
    ] {
        assert!(search(scope.clone(), "original_bytes").is_empty());
        for text in ["payloadword", r#""\"payloadword\" at C:\\Work""#] {
            let rows = search(scope.clone(), text);
            assert_eq!(rows.len(), 1, "{scope:?} {text}");
            assert!(rows[0]
                .description
                .contains(r#"result "payloadword" at C:\Work"#));
            if scope.is_none() {
                assert!(matches!(
                    rows[0].action,
                    HistoryAction::Hit { revision: 1, .. }
                ));
            }
        }
    }
    for text in ["suffix", "---"] {
        let rows = search(None, text);
        assert_eq!(rows.len(), 1);
        assert!(rows[0].description.contains("needlesuffix"));
        assert!(matches!(
            rows[0].action,
            HistoryAction::Hit { revision: 2, .. }
        ));
    }
    let mut exact = recorded_run(temp.path());
    exact.id = "codex:exact".into();
    exact.entries[0].text = "needle payloadword".into();
    data.plugin_data()
        .apply(
            project_data::store::SHARED,
            &rows::run_mutations(&exact, REV_ABSENT),
        )
        .unwrap();
    let rows = search(None, "needle");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].id, exact.id);
    assert_eq!(search(Some(ResumeScope::All), "payloadword").len(), 2);
}

#[test]
fn palette_history_project_follows_last_cwd_but_resume_keeps_original_project() {
    use agent_proto::agents::rows;
    use yinz_bus::command_palette::ResumeScope;
    let (temp, data) = repository();
    let shop = temp.path().join("shop");
    let news = temp.path().join("news");
    for (name, root) in [("shop", &shop), ("news", &news)] {
        fs::create_dir(root).unwrap();
        register_project(&data, name, root);
    }
    let mut record = recorded_run(&news);
    record.start_cwd = Some(shop.to_str().unwrap().into());
    record.entries[0].text = "controlword".into();
    data.plugin_data()
        .apply(
            project_data::store::SHARED,
            &rows::run_mutations(&record, REV_ABSENT),
        )
        .unwrap();
    let search = |scope, text: &str| search_palette_history(temp.path(), &data, scope, text);
    for text in ["", "controlword"] {
        assert_eq!(
            search(None, &format!("project:news {text}"))[0].id,
            record.id
        );
        assert!(search(None, &format!("project:shop {text}")).is_empty());
    }
    let trees = search(Some(ResumeScope::Worktrees), "project:shop");
    assert_eq!(trees[0].id, shop.to_str().unwrap());
    let results = search(Some(ResumeScope::All), "project:shop controlword");
    let (reply, commands) = run(
        &request(temp.path(), AgentAction::History(results[0].action.clone())),
        &data,
    );
    assert!(matches!(reply.unwrap(), AgentReply::Launched(_)));
    assert_eq!(commands[0].cwd.as_deref(), Some(shop.as_path()));
}

#[test]
fn palette_history_limits_fragment_fallback_without_limiting_indexed_history() {
    use agent_proto::agents::rows;
    use yinz_bus::command_palette::{
        query::{AgentQuery, ARCHIVE_FIELDS},
        HistoryAction, HistoryReply, ResumeScope,
    };
    let (temp, data) = repository();
    let mut record = recorded_run(temp.path());
    record.entries[0].text = "oldindexed oldfragment".into();
    record.revision = 4001;
    let mut writes = rows::run_mutations(&record, REV_ABSENT);
    let entry = &mut record.entries[0];
    entry.text = "newfragment".into();
    for revision in 2..=4001 {
        entry.revision = revision;
        writes.push(rows::entry_mutation(&record.id, &record.host_id, entry));
    }
    data.plugin_data()
        .apply(project_data::store::SHARED, &writes)
        .unwrap();
    for (text, expected) in [
        ("oldindexed", Some(1)),
        ("ldfragment", None),
        ("ewfragment", Some(4001)),
    ] {
        let query = AgentQuery::parse(text, ARCHIVE_FIELDS).unwrap();
        let action = AgentAction::History(HistoryAction::Search(query));
        let AgentReply::History(HistoryReply::Rows { rows, status, .. }) =
            run(&request(temp.path(), action), &data).0.unwrap()
        else {
            panic!()
        };
        assert!(status.contains("Partial"));
        assert_eq!(rows.len(), usize::from(expected.is_some()));
        if let Some(rev) = expected {
            assert!(matches!(rows[0].action, HistoryAction::Hit {revision, ..} if revision == rev));
        }
    }
    let directory = ResumeScope::Directory(temp.path().to_str().unwrap().into());
    let scoped = search_palette_history(temp.path(), &data, Some(directory), "ldfragment");
    assert_eq!(scoped[0].id, record.id);
}

#[test]
fn palette_history_oldest_order_keeps_the_oldest_of_too_many_hits() {
    use agent_proto::agents::rows;
    use yinz_bus::command_palette::HistoryAction;
    let (temp, data) = repository();
    let mut record = recorded_run(temp.path());
    record.entries[0].text = "commonword".into();
    record.id = "codex:oldest".into();
    let mut writes = rows::run_mutations(&record, REV_ABSENT);
    record.id = "codex:newer".into();
    record.revision = 4001;
    writes.extend(rows::run_mutations(&record, REV_ABSENT));
    let entry = &mut record.entries[0];
    for revision in 2..=4001 {
        entry.revision = revision;
        writes.push(rows::entry_mutation(&record.id, &record.host_id, entry));
    }
    data.plugin_data()
        .apply(project_data::store::SHARED, &writes)
        .unwrap();
    let search = |text: &str| search_palette_history(temp.path(), &data, None, text);
    // The newer run alone has more matches than one search reads.
    let newest = search("commonword");
    assert_eq!(newest.len(), 1);
    assert_eq!(newest[0].id, "codex:newer");
    let oldest = search("sort:oldest commonword");
    assert_eq!(oldest.len(), 2);
    assert_eq!(oldest[0].id, "codex:oldest");
    assert_eq!(oldest[1].id, "codex:newer");
    // A run with several matches still opens at the newest one that was read.
    assert!(matches!(oldest[1].action, HistoryAction::Hit { revision, .. } if revision > 1));
}

#[test]
fn palette_history_search_opens_only_visible_omission_quotes() {
    use yinz_bus::command_palette::{HistoryAction, HistoryReply, ResumeScope};
    let (temp, data) = repository();
    let text = "[earlier assistant content omitted from bounded hook payload]";
    let mut recorded = recorded_run(temp.path());
    recorded.entries[0].text = text.into();
    recorded.entries[0].event_id = Some(r#"omitted:["archived","turn"]"#.into());
    data.plugin_data()
        .apply(
            project_data::store::SHARED,
            &agent_proto::agents::rows::run_mutations(&recorded, REV_ABSENT),
        )
        .unwrap();
    let search = |scope, query: &str| search_palette_history(temp.path(), &data, scope, query);
    let directory = ResumeScope::Directory(temp.path().to_str().unwrap().into());
    assert!(search(Some(ResumeScope::All), "omitted").is_empty());
    assert!(search(Some(directory.clone()), "mitt").is_empty());
    for query in ["omitted", "mitt"] {
        assert!(search(None, query).is_empty());
    }
    let mut quoted = recorded.entries[0].clone();
    quoted.event_id = None;
    quoted.revision = 2;
    data.plugin_data()
        .apply(
            project_data::store::SHARED,
            &[agent_proto::agents::rows::entry_mutation(
                &recorded.id,
                &recorded.host_id,
                &quoted,
            )],
        )
        .unwrap();
    for (scope, query) in [(ResumeScope::All, "omitted"), (directory, "mitt")] {
        let rows = search(Some(scope), query);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, recorded.id);
    }
    for query in ["omitted", "mitt"] {
        let rows = search(None, query);
        assert_eq!(rows.len(), 1);
        assert!(matches!(
            &rows[0].action,
            HistoryAction::Hit { revision: 2, .. }
        ));
        let action = AgentAction::History(rows[0].action.clone());
        let (reply, commands) = run(&request(temp.path(), action), &data);
        assert!(commands.is_empty());
        let AgentReply::History(HistoryReply::Run { events, .. }) = reply.unwrap() else {
            panic!("expected matching conversation")
        };
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].markdown, text);
    }
}
