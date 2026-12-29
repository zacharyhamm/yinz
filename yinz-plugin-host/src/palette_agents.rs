//! Blocking native palette work. No Git operation or launch wait runs on screen.
use super::agent_control;
use super::agent_launch::{
    available_worktrees, branch_exists, host_checkout_path, prepare_agent_with_plan,
    primary_worktree, selected_worktree, spawn_agent_prepared, AgentSpawnError, PreparedAgent,
};
use super::web_agents::CheckoutIdentity;
use std::path::{Path, PathBuf};
use std::sync::atomic;
use std::time::Duration;
use yinz_agent_runtime::launch::OfferedProvider;
use yinz_bus::command_palette::{
    AgentAction, AgentChoice, AgentProject, AgentReply, AgentRequest, AgentSpawn, HostDestination,
    HostLaunch, Instruction, SavedProject,
};
use yinz_bus::pty::PtyInstruction;
use yinz_bus::screen::ScreenInstruction;
use yinz_bus::thread_bus::ThreadSenders;
use yinz_runtime::errors::prelude::*;
use yinz_storage::data_access::DataAccess;
use yinz_types::agent::control::AgentPlacement;
use yinz_types::agent::AgentSpawnSpec;
use yinz_types::command::PaneTarget;
use yinz_types::data::{GetPaneCwdResponse, PaneInfo};

#[path = "palette_history.rs"]
pub(crate) mod history;

pub(crate) fn labels(
    request: yinz_bus::command_palette::AgentLabelsRequest,
    senders: &ThreadSenders,
    data: &DataAccess,
) {
    let labels = compute_labels(request.sources, data, false);
    senders
        .send_to_screen(ScreenInstruction::CommandPalette(
            Instruction::AgentLabels {
                client: request.client,
                opening: request.opening,
                revision: request.revision,
                labels,
            },
        ))
        .context("replying with palette agent labels")
        .non_fatal();
}

pub(crate) fn compute_labels(
    sources: Vec<yinz_bus::command_palette::AgentLabelSource>,
    data: &DataAccess,
    main_only: bool,
) -> Result<std::collections::BTreeMap<String, yinz_bus::command_palette::AgentLabels>, String> {
    agent_control::projects(data).map(|rows| {
        let mut labels = resolve_labels(
            sources.clone(),
            &project_data::projects::from_rows(&rows),
            &crate::project_provider::presentation_snapshot(),
        );
        for source in &sources {
            if let Some(run) = &source.run
                && let Err(error) = history::list_history(
                    data,
                    run,
                    main_only,
                    labels.entry(source.id.clone()).or_default(),
                )
            {
                log::error!("Could not read agent list history: {error}");
            }
        }
        labels
    })
}

fn resolve_labels(
    sources: Vec<yinz_bus::command_palette::AgentLabelSource>,
    registry: &project_data::projects::Registry,
    repositories: &project_data::projects::Probed,
) -> std::collections::BTreeMap<String, yinz_bus::command_palette::AgentLabels> {
    sources
        .into_iter()
        .filter_map(|source| {
            let location = agent_proto::agents::checkout_location(
                source.host.as_deref(),
                source.cwd.as_deref(),
            )?;
            // Project membership may be inherited. A branch requires an exact checkout.
            let project =
                project_data::projects::project_for_cwd(repositories, registry, &location)
                    .map(|project| project.name.clone())
                    .unwrap_or_default();
            let branch = repositories
                .get(&location)
                .and_then(|repository| repository.branch.clone())
                .unwrap_or_default();
            Some((
                source.id,
                yinz_bus::command_palette::AgentLabels {
                    project,
                    branch,
                    ..Default::default()
                },
            ))
        })
        .collect()
}

pub(crate) fn handle(mut request: AgentRequest, senders: &ThreadSenders, data: &DataAccess) {
    if let AgentAction::Usage { provider } = &request.action {
        let usage = crate::provider_usage::collect(provider);
        senders
            .send_to_screen(ScreenInstruction::CommandPalette(Instruction::UsageReply {
                client: request.client,
                opening: request.opening,
                view: request.step,
                usage,
            }))
            .context("replying to palette usage query")
            .non_fatal();
        return;
    }
    if matches!(request.action, AgentAction::PromptLibrary) {
        senders
            .send_to_screen(ScreenInstruction::CommandPalette(
                Instruction::PromptLibraryLoaded {
                    client: request.client,
                    opening: request.opening,
                    view: request.step,
                    prompts: history::prompt_library(data).map(Into::into),
                },
            ))
            .context("replying to palette prompt library query")
            .non_fatal();
        return;
    }
    // A newly opened shell can precede the first cwd broadcast. Query the captured
    // pane, never whichever pane happens to be focused when this worker runs.
    if request.source.process.cwd.is_none()
        && !matches!(
            request.action,
            AgentAction::History(_) | AgentAction::Prompt { .. }
        )
    {
        let (tx, rx) = crossbeam::channel::bounded(1);
        if senders
            .send_to_pty(PtyInstruction::GetPaneCwd {
                pane_id: request.source.id,
                response_channel: tx,
            })
            .is_ok()
            && let Ok(GetPaneCwdResponse::Ok(cwd)) = rx.recv_timeout(Duration::from_secs(5))
        {
            request.source.process.cwd = cwd.into_os_string().into_string().ok();
        }
    }
    let reply = execute(&request, senders, data);
    senders
        .send_to_screen(ScreenInstruction::CommandPalette(Instruction::AgentReply {
            client: request.client,
            opening: request.opening,
            step: request.step,
            reply,
        }))
        .context("replying to native agent palette")
        .non_fatal();
}

fn still_wanted(request: &AgentRequest) -> Result<(), String> {
    if request.active.load(atomic::Ordering::Acquire) {
        Ok(())
    } else {
        Err("Agent action cancelled".into())
    }
}

fn current_source(request: &AgentRequest, senders: &ThreadSenders) -> Result<PaneInfo, String> {
    still_wanted(request)?;
    let (tx, rx) = crossbeam::channel::bounded(1);
    senders
        .send_to_screen(ScreenInstruction::GetPaneInfo {
            pane_id: request.source.id,
            response_channel: tx,
        })
        .map_err(|e| format!("cannot inspect source pane: {e}"))?;
    let pane = rx
        .recv_timeout(Duration::from_secs(5))
        .map_err(|e| format!("cannot inspect source pane: {e}"))?
        .ok_or("Source pane no longer exists")?;
    if pane.process.target != request.source.process.target {
        return Err("Source pane location changed; reopen the palette".into());
    }
    if matches!(
        request.action,
        AgentAction::Duplicate { .. } | AgentAction::Fork
    ) && (pane.process.agent.is_none()
        || pane
            .process
            .agent
            .as_ref()
            .map(|a| (&a.kind, &a.session_id))
            != request
                .source
                .process
                .agent
                .as_ref()
                .map(|a| (&a.kind, &a.session_id)))
    {
        return Err("Source agent changed or is unavailable; reopen the palette".into());
    }
    Ok(pane)
}

fn project_root(
    project: &AgentProject,
    data: &DataAccess,
) -> Result<(PathBuf, Option<project_data::projects::Project>), String> {
    let registered = match project {
        AgentProject::Repository(root) => return Ok((primary_worktree(root)?, None)),
        AgentProject::Registered(name) => registered_project(name, data)?,
        AgentProject::Saved(project) => validate_folder(project, data)?,
    };
    Ok((PathBuf::from(&registered.root), Some(registered)))
}

fn registered_project(
    name: &str,
    data: &DataAccess,
) -> Result<project_data::projects::Project, String> {
    project_data::projects::from_rows(&agent_control::projects(data)?)
        .get(name)
        .cloned()
        .ok_or_else(|| "Project no longer exists. Select it again.".into())
}

fn validate_folder(
    project: &SavedProject,
    data: &DataAccess,
) -> Result<project_data::projects::Project, String> {
    let registered = registered_project(&project.name, data)?;
    if !agent_control::Directory::project(Path::new(&registered.root))
        .is_ok_and(|dir| dir.matches(project))
    {
        return Err("Project folder changed. Select it again.".into());
    }
    Ok(registered)
}

fn is_project_folder(project: &project_data::projects::Project, root: &Path) -> bool {
    // A custom provider can identify a folder without Git. A broken .git
    // entry (including a dangling symlink) must still surface the Git error.
    project.worktree_status.is_none()
        && project.common_dir.is_none()
        && root.is_dir()
        && root
            .join(".git")
            .symlink_metadata()
            .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
}

fn project_path(path: &str, senders: &ThreadSenders) -> Result<PathBuf, String> {
    if path.trim().is_empty() {
        return Err("Project path is required".into());
    }
    let path = Path::new(path);
    let Ok(tail) = path.strip_prefix("~") else {
        return Ok(path.to_owned());
    };
    let context = senders.context().map_err(|error| format!("{error:#}"))?;
    let home = context
        .paths
        .home_dir()
        .filter(|home| home.is_absolute())
        .ok_or("Home directory unavailable. Enter an absolute project path.")?;
    Ok(home.join(tail))
}

fn project_name<'a>(name: &'a str, path: &'a Path) -> Result<&'a str, String> {
    match name.trim() {
        "" => path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| "Project path must end in a folder name".into()),
        name => Ok(name),
    }
}

pub(crate) fn execute(
    request: &AgentRequest,
    senders: &ThreadSenders,
    data: &DataAccess,
) -> Result<AgentReply, String> {
    use AgentAction::*;
    let source = match &request.action {
        History(action) => return history::execute(request, action, senders, data),
        Prompt {
            pane_id,
            session_id,
            peer,
            submission_id,
        } => {
            let prompt = request
                .values
                .first()
                .filter(|v| !v.trim().is_empty())
                .ok_or("Enter a prompt")?;
            still_wanted(request)?;
            // An absent pin makes agent control unguarded, so a stale form could
            // replace the draft in a different conversation.
            let session_id = session_id.as_ref().filter(|id| !id.is_empty()).ok_or(
                "Agent has no conversation ID; refresh agent info before sending a prompt",
            )?;
            use yinz_types::agent::control::{AgentRequest as ControlRequest, WebAgentAction};
            let response = if let Some(peer) = peer {
                prompt_peer(
                    senders
                        .context()
                        .map_err(|error| format!("{error:#}"))?
                        .paths
                        .socket_dir(),
                    &peer.socket,
                    ControlRequest::WebPeerGuarded {
                        expected_instance: peer.instance.clone(),
                        pane_id: *pane_id,
                        expected_kind: peer.kind.clone(),
                        expected_session_id: session_id.clone(),
                        action: WebAgentAction::Prompt {
                            text: prompt.clone(),
                            submission_id: submission_id.clone(),
                        },
                    },
                )?
            } else {
                let prompt_request = ControlRequest::Prompt {
                    pane_id: *pane_id,
                    expected_session_id: Some(session_id.clone()),
                    submission_id: Some(submission_id.clone()),
                    preserve_draft: false,
                    prompt: prompt.clone(),
                    wait: false,
                    timeout_ms: 30_000,
                    accept_steered: true,
                };
                agent_control::control_agent(prompt_request, request.client, senders, data)
            };
            return Ok(AgentReply::Prompted(response));
        },
        _ => current_source(request, senders)?,
    };
    let choice = |label: String, description: String, action| AgentChoice {
        label,
        description,
        action,
    };
    let choices = |title: String, choices| Ok(AgentReply::Choices { title, choices });
    match &request.action {
        History(_) | Prompt { .. } | Usage { .. } | PromptLibrary => {
            unreachable!("handled above")
        },
        OpenTerminal(project) => {
            validate_folder(project, data)?;
            Ok(AgentReply::OpenTerminal(project.clone()))
        },
        CreateProject | AdoptProject(_) => {
            let adopt = matches!(request.action, AdoptProject(_));
            let here = request
                .source
                .process
                .cwd
                .as_deref()
                .filter(|_| adopt && !source.process.target.is_remote());
            if request.values.is_empty() {
                return Ok(AgentReply::Form {
                    title: if adopt {
                        "Adopt existing project"
                    } else {
                        "Create new project"
                    }
                    .into(),
                    labels: vec![
                        if here.is_some() {
                            "Project path (blank: current directory)"
                        } else {
                            "Project path"
                        }
                        .into(),
                        if adopt {
                            "Project name"
                        } else {
                            "Project name (default: folder name)"
                        }
                        .into(),
                    ],
                    submit: if adopt { "Adopt" } else { "Create" }.into(),
                    action: request.action.clone(),
                });
            }
            let [path, name] = request.values.as_slice() else {
                return Err("Project path is required".into());
            };
            let destination = if let Some(cwd) = here
                && path.trim().is_empty()
            {
                PathBuf::from(cwd)
            } else {
                project_path(path, senders)?
            };
            if !destination.is_absolute() {
                return Err("Project path must be absolute".into());
            }
            still_wanted(request)?;
            let project = if adopt {
                agent_control::adopt_project(name, &destination, senders, data)?
            } else {
                agent_control::create_project(
                    project_name(name, &destination)?,
                    &destination,
                    None,
                    senders,
                    data,
                )?
            };
            Ok(AgentReply::ProjectSaved(project))
        },
        NewProject(spawn) => {
            let kind = &spawn.kind;
            if request.values.is_empty() {
                return Ok(AgentReply::Form {
                    title: format!("Spawn {kind} agent in new project"),
                    labels: vec![
                        "Project name (default: folder name)".into(),
                        "Destination directory (absolute local path)".into(),
                    ],
                    submit: "Create and launch".into(),
                    action: request.action.clone(),
                });
            }
            let [name, destination] = request.values.as_slice() else {
                return Err("Destination directory is required".into());
            };
            let destination = project_path(destination, senders)?;
            let name = project_name(name, &destination)?.to_owned();
            if source.process.target.is_bubblewrap() {
                let (root, parent) = agent_control::new_project_destination(&destination)?;
                agent_control::check_new_directory(&root)?;
                return Ok(confirm_host(
                    spawn,
                    format!("Create project {name} at {}", root.display()),
                    HostDestination::NewProject {
                        name,
                        destination,
                        resolved: root,
                        parent: parent.into_handle(),
                    },
                ));
            }
            launch_new_project(request, senders, data, spawn, name, destination, None)
        },
        LaunchOnHost(launch) => {
            let spawn = &launch.spawn;
            match &launch.destination {
                HostDestination::NewProject {
                    name,
                    destination,
                    resolved,
                    parent,
                } => {
                    let (root, current) = agent_control::new_project_destination(destination)?;
                    if root != *resolved || !current.matches_handle(parent) {
                        return Err(DESTINATION_CHANGED.into());
                    }
                    agent_control::check_new_directory(&root)?;
                    launch_new_project(
                        request,
                        senders,
                        data,
                        spawn,
                        name.clone(),
                        root,
                        Some(current.identity()),
                    )
                },
                HostDestination::Folder(project) => {
                    launch_folder(request, senders, data, spawn, project)
                },
                HostDestination::Checkout {
                    project,
                    path,
                    branch,
                    ..
                } => launch_checkout(
                    request,
                    senders,
                    data,
                    spawn,
                    project,
                    path.as_deref(),
                    branch.clone(),
                ),
            }
        },
        Start { spawn, project } => {
            let registry = project_data::projects::from_rows(&agent_control::projects(data)?);
            let action = match project.as_ref().filter(|name| registry.contains_key(*name)) {
                Some(name) => Worktrees {
                    spawn: spawn.clone(),
                    project: AgentProject::Registered(name.clone()),
                },
                None => Projects(spawn.clone()),
            };
            execute(
                &AgentRequest {
                    action,
                    ..request.clone()
                },
                senders,
                data,
            )
        },
        Projects(spawn) => {
            let registry = project_data::projects::from_rows(&agent_control::projects(data)?);
            let mut entries = vec![choice(
                "Create new project…".into(),
                String::new(),
                NewProject(spawn.clone()),
            )];
            entries.push(choice(
                "Adopt existing project…".into(),
                "Remember an existing folder".into(),
                AdoptProject(Some(spawn.clone())),
            ));
            entries.extend(registry.values().map(|p| {
                choice(
                    p.name.clone(),
                    p.root.clone(),
                    Worktrees {
                        spawn: spawn.clone(),
                        project: AgentProject::Registered(p.name.clone()),
                    },
                )
            }));
            if !request.source.process.target.is_remote()
                && let Some(cwd) = request.source.process.cwd.as_deref()
                && let Ok(root) = primary_worktree(Path::new(cwd))
            {
                entries.push(choice(
                    "Caller’s repository".into(),
                    root.display().to_string(),
                    Worktrees {
                        spawn: spawn.clone(),
                        project: AgentProject::Repository(root),
                    },
                ));
            }
            choices("Choose project".into(), entries)
        },
        Worktrees { spawn, project } => {
            let (root, registered) = project_root(project, data)?;
            let worktrees = available_worktrees(&root);
            if worktrees.is_err()
                && let Some(saved) = &registered
                && is_project_folder(saved, &root)
            {
                let folder = match project {
                    AgentProject::Saved(folder) => folder.clone(),
                    _ => agent_control::Directory::project(&root)?.saved(saved.name.clone()),
                };
                return choices(
                    format!("{} · Project folder", saved.name),
                    vec![
                        choice(
                            format!("Spawn {} agent", spawn.kind),
                            saved.root.clone(),
                            ProjectFolder {
                                spawn: spawn.clone(),
                                project: folder,
                            },
                        ),
                        choice(
                            "Change project…".into(),
                            String::new(),
                            Projects(spawn.clone()),
                        ),
                    ],
                );
            }
            let name = registered
                .map(|p| p.name)
                .unwrap_or_else(|| root.display().to_string());
            let mut entries = vec![choice(
                "Create new worktree…".into(),
                String::new(),
                Checkout {
                    spawn: spawn.clone(),
                    project: project.clone(),
                    path: None,
                },
            )];
            entries.extend(worktrees?.into_iter().map(|w| {
                choice(
                    w.branch.unwrap_or_else(|| "Detached HEAD".into()),
                    w.path.display().to_string(),
                    Checkout {
                        spawn: spawn.clone(),
                        project: project.clone(),
                        path: Some(w.path),
                    },
                )
            }));
            entries.push(choice(
                "Change project…".into(),
                String::new(),
                Projects(spawn.clone()),
            ));
            choices(format!("{name} · Worktrees"), entries)
        },
        Checkout {
            spawn,
            project,
            path,
        } => {
            let branch = if path.is_none() {
                let Some(value) = request.values.first() else {
                    return Ok(AgentReply::Form {
                        title: "Create new worktree".into(),
                        labels: vec!["Branch name".into()],
                        submit: "Launch".into(),
                        action: request.action.clone(),
                    });
                };
                if value.trim().is_empty() {
                    return Err("Branch name is required".into());
                }
                Some(value.clone())
            } else {
                None
            };
            launch_checkout(
                request,
                senders,
                data,
                spawn,
                project,
                path.as_deref(),
                branch,
            )
        },
        ProjectFolder { spawn, project } => launch_folder(request, senders, data, spawn, project),
        Current(spawn) => {
            let cwd = request
                .source
                .process
                .cwd
                .as_deref()
                .ok_or("Opening pane has no working directory")?;
            let target = request.source.process.target.clone();
            let spec = AgentSpawnSpec {
                kind: Some(spawn.kind.clone()),
                allow_outside_worktree: Some(true),
                ..Default::default()
            };
            launch(request, senders, data, spec, |_, p| {
                existing_command(&*agent_control::session_paths(senders)?, p, cwd, target)
            })
        },
        Fork => choices(
            "Fork focused agent · Choose agent".into(),
            yinz_agent_runtime::launch::offered()
                .into_iter()
                .map(|kind| choice(kind.clone(), String::new(), Duplicate { kind: Some(kind) }))
                .collect(),
        ),
        Duplicate { kind } => {
            let agent = source
                .process
                .agent
                .as_ref()
                .ok_or("Focused pane is not an agent")?;
            let kind = kind.as_ref().unwrap_or(&agent.kind);
            let cwd = source_directory(agent, source.process.cwd.as_deref())?;
            let spec = AgentSpawnSpec {
                kind: Some(kind.clone()),
                ..Default::default()
            };
            launch(request, senders, data, spec, |_, p| {
                existing_command(
                    &*agent_control::session_paths(senders)?,
                    p,
                    cwd,
                    source.process.target.clone(),
                )
            })
        },
    }
}

const DESTINATION_CHANGED: &str = "Launch destination changed. Select it again";

fn confirm_host(spawn: &AgentSpawn, action: String, destination: HostDestination) -> AgentReply {
    AgentReply::ConfirmHost {
        question: format!(
            "Launch {} on the session host outside Bubblewrap? {action}.",
            spawn.kind
        ),
        launch: Box::new(HostLaunch {
            spawn: spawn.clone(),
            destination,
        }),
    }
}

fn launch_new_project(
    request: &AgentRequest,
    senders: &ThreadSenders,
    data: &DataAccess,
    spawn: &AgentSpawn,
    name: String,
    destination: PathBuf,
    parent: Option<yinz_types::agent::control::DirectoryIdentity>,
) -> Result<AgentReply, String> {
    current_source(request, senders)?;
    Ok(AgentReply::Launched(super::agent_launch::selected_control(
        &spawn.kind,
        || {
            agent_control::spawn_new_project(
                name,
                destination,
                parent,
                AgentSpawnSpec {
                    kind: Some(spawn.kind.clone()),
                    ..Default::default()
                },
                spawn.placement.clone(),
                request.client,
                senders,
                data,
            )
        },
    )))
}

/// An external worktree still belongs to its primary checkout. Inherit the
/// sandbox so preparation rejects the path before starting the agent.
fn inherits_bubblewrap(
    target: &PaneTarget,
    cwd: &Path,
    folder: Option<&project_data::projects::Project>,
) -> Result<bool, String> {
    let Some(root) = target.bubblewrap_root() else {
        return Ok(false);
    };
    let root = root
        .canonicalize()
        .map_err(|e| format!("Resolve Bubblewrap root: {e}"))?;
    let primary = match primary_worktree(cwd) {
        Ok(primary) => primary,
        Err(_) if folder.is_some_and(|project| is_project_folder(project, cwd)) && cwd != root => {
            return Ok(false);
        },
        Err(error) => return Err(error),
    };
    let primary = primary
        .canonicalize()
        .map_err(|e| format!("Resolve primary checkout: {e}"))?;
    Ok(primary == root)
}

fn launch_folder(
    request: &AgentRequest,
    senders: &ThreadSenders,
    data: &DataAccess,
    spawn: &AgentSpawn,
    project: &SavedProject,
) -> Result<AgentReply, String> {
    let target = &request.source.process.target;
    let resolve = || {
        let registered = validate_folder(project, data)?;
        inherits_bubblewrap(target, &project.root, Some(&registered))
    };
    let bubblewrap = resolve()?;
    if matches!(request.action, AgentAction::LaunchOnHost(_)) {
        if bubblewrap {
            return Err(DESTINATION_CHANGED.into());
        }
    } else if target.is_bubblewrap() && !bubblewrap {
        return Ok(confirm_host(
            spawn,
            format!(
                "Open project {} in {}",
                project.name,
                project.root.display()
            ),
            HostDestination::Folder(project.clone()),
        ));
    }
    let spec = AgentSpawnSpec {
        kind: Some(spawn.kind.clone()),
        allow_outside_worktree: Some(true),
        bubblewrap,
        ..Default::default()
    };
    launch(request, senders, data, spec, |spec, provider| {
        spec.bubblewrap = resolve()?;
        if spec.bubblewrap != bubblewrap {
            return Err(DESTINATION_CHANGED.into());
        }
        let paths = agent_control::session_paths(senders)?;
        let prepared = if bubblewrap {
            prepare_agent_with_plan(
                &paths,
                spec,
                project.root.clone(),
                None,
                data,
                &senders.session.current(),
                |spec| provider.plan(spec),
            )
        } else {
            existing_command(
                &paths,
                provider,
                project.root.to_str().ok_or("Project path must be UTF-8")?,
                PaneTarget::Local,
            )
        }?;
        validate_folder(project, data)
            .map_err(|error| AgentSpawnError::failed(error, Some(prepared.resources())))?;
        Ok(prepared)
    })
}

fn launch_checkout(
    request: &AgentRequest,
    senders: &ThreadSenders,
    data: &DataAccess,
    spawn: &AgentSpawn,
    project: &AgentProject,
    path: Option<&Path>,
    branch: Option<String>,
) -> Result<AgentReply, String> {
    let target = &request.source.process.target;
    let resolve = || {
        let (mut spec, cwd) = project_launch(&spawn.kind, project, path, branch.clone(), data)?;
        spec.bubblewrap = inherits_bubblewrap(target, &cwd, None)?;
        Ok::<_, String>((spec, cwd))
    };
    let (spec, selected) = resolve()?;
    // A linked checkout can be replaced while its Git directory stays intact.
    let directory = agent_control::Directory::project(&selected)?;
    let original = CheckoutIdentity::open(&selected)?;
    let approved = if let AgentAction::LaunchOnHost(launch) = &request.action
        && let HostDestination::Checkout {
            directory: expected,
            git_directory,
            destination,
            ..
        } = &launch.destination
    {
        if spec.bubblewrap
            || !directory.matches_handle(expected)
            || !original.matches(git_directory)?
            || host_checkout_path(&spec, &selected, data)? != *destination
        {
            return Err(DESTINATION_CHANGED.into());
        }
        Some(destination)
    } else if target.is_bubblewrap() && !spec.bubblewrap {
        let destination = host_checkout_path(&spec, &selected, data)?;
        let action = match &branch {
            Some(branch) => format!("Create worktree {branch} at {}", destination.display()),
            None => format!("Open checkout {}", destination.display()),
        };
        return Ok(confirm_host(
            spawn,
            action,
            HostDestination::Checkout {
                project: project.clone(),
                path: path.map(Path::to_owned),
                branch,
                directory: directory.into_handle(),
                git_directory: original.into_handle(),
                destination,
            },
        ));
    } else {
        None
    };
    launch(request, senders, data, spec, |spec, provider| {
        let (current, cwd) = resolve()?;
        original.verify(&cwd)?;
        if cwd != selected || !directory.is_current() {
            return Err("Selected checkout changed during pane reservation".into());
        }
        if current.bubblewrap != spec.bubblewrap {
            return Err(DESTINATION_CHANGED.into());
        }
        if let Some(destination) = approved
            && host_checkout_path(&current, &cwd, data)? != *destination
        {
            return Err(DESTINATION_CHANGED.into());
        }
        *spec = current;
        let prepared = prepare_agent_with_plan(
            &*agent_control::session_paths(senders)?,
            spec,
            cwd,
            None,
            data,
            &senders.session.current(),
            |spec| provider.plan(spec),
        )?;
        if let Some(destination) = approved
            && prepared.cwd.canonicalize().as_ref().ok() != Some(destination)
        {
            return Err(AgentSpawnError::failed(
                DESTINATION_CHANGED,
                Some(prepared.resources()),
            ));
        }
        Ok(prepared)
    })
}

pub(super) fn project_launch(
    kind: &str,
    project: &AgentProject,
    path: Option<&Path>,
    branch: Option<String>,
    data: &DataAccess,
) -> Result<(AgentSpawnSpec, PathBuf), String> {
    let (root, registered) = project_root(project, data)?;
    let cwd = if let Some(path) = path {
        selected_worktree(&root, path)?
    } else {
        root
    };
    let spec = AgentSpawnSpec {
        kind: Some(kind.to_owned()),
        branch: branch.clone(),
        base: branch.as_ref().map(|_| {
            let default = yinz_agent_runtime::launch::DEFAULT_BASE;
            if branch_exists(&cwd, default) {
                default.into()
            } else {
                // Worktree creation resolves HEAD in the primary checkout.
                "HEAD".into()
            }
        }),
        worktree_dir: registered
            .as_ref()
            .filter(|_| branch.is_some())
            .and_then(|p| p.worktree_dir.clone()),
        // An explicitly selected checkout is reused exactly, including detached HEAD.
        allow_outside_worktree: Some(path.is_some()),
        ..Default::default()
    };
    Ok((spec, cwd))
}

pub(super) fn source_directory<'a>(
    agent: &'a yinz_types::agent::AgentInfo,
    pane_cwd: Option<&'a str>,
) -> Result<&'a str, &'static str> {
    agent
        .cwd
        .as_deref()
        .filter(|cwd| !cwd.is_empty())
        .or(pane_cwd)
        .ok_or("Source agent has no working directory")
}

fn existing_command(
    paths: &yinz_runtime::RuntimePaths,
    provider: &OfferedProvider,
    cwd: &str,
    target: PaneTarget,
) -> Result<PreparedAgent, AgentSpawnError> {
    let (mut command, _) = provider.plan(&AgentSpawnSpec {
        hooks: Some(!target.is_remote()),
        ..Default::default()
    })?;
    command.target = target;
    prepare_existing_command(paths, cwd, command)
}

pub(super) fn prepare_existing_command(
    paths: &yinz_runtime::RuntimePaths,
    cwd: &str,
    mut command: yinz_types::command::CommandToRun,
) -> Result<PreparedAgent, AgentSpawnError> {
    if !command.target.is_remote() && !Path::new(cwd).is_dir() {
        return Err("Agent directory no longer exists".into());
    }
    command.cwd = Some(cwd.into());
    yinz_agent_runtime::pi::prepare_command(&mut command, &paths.agent_environment())?;
    Ok(PreparedAgent {
        git: Vec::new(),
        command,
        cwd: cwd.into(),
        branch: None,
        requested_branch: None,
        reused: false,
    })
}

fn launch(
    request: &AgentRequest,
    senders: &ThreadSenders,
    data: &DataAccess,
    spec: AgentSpawnSpec,
    prepare: impl FnOnce(
        &mut AgentSpawnSpec,
        &OfferedProvider,
    ) -> Result<PreparedAgent, AgentSpawnError>,
) -> Result<AgentReply, String> {
    let source_pane = if matches!(request.action, AgentAction::Duplicate { .. }) {
        Some(
            request
                .terminal_source
                .clone()
                .ok_or("Source pane changed or is unavailable; reopen the palette")?,
        )
    } else {
        None
    };
    current_source(request, senders)?;
    let kind = spec.kind.as_deref().ok_or("Provider is unavailable")?;
    let provider = if matches!(
        request.action,
        AgentAction::Duplicate { kind: None } | AgentAction::History(_)
    ) {
        OfferedProvider::from_live_agent(kind)
    } else {
        OfferedProvider::resolve(kind)
    };
    let Some(provider) = provider else {
        return Ok(AgentReply::Launched(
            AgentSpawnError::from("Provider is unavailable").into_response(),
        ));
    };
    let prepare = |spec: &mut AgentSpawnSpec| {
        let mut prepared = prepare(spec, &provider)?;
        current_source(request, senders)
            .map_err(|error| AgentSpawnError::failed(error, Some(prepared.resources())))?;
        mark_agent_command(&mut prepared.command);
        Ok(prepared)
    };
    let placement = match &request.action {
        AgentAction::LaunchOnHost(launch) => launch.spawn.placement.clone(),
        AgentAction::Current(spawn)
        | AgentAction::ProjectFolder { spawn, .. }
        | AgentAction::Checkout { spawn, .. } => spawn.placement.clone(),
        _ => AgentPlacement::Automatic,
    };
    let response = match spawn_agent_prepared(
        placement,
        source_pane,
        spec,
        request.client,
        senders,
        data,
        Some(&provider),
        prepare,
    ) {
        Ok(spawned) => agent_control::register_spawned_agent(senders, spawned),
        Err(error) => error.into_response(),
    };
    Ok(AgentReply::Launched(response))
}

pub(super) fn mark_agent_command(command: &mut yinz_types::command::CommandToRun) {
    if command.path != Path::new("env") {
        command
            .args
            .insert(0, command.path.to_string_lossy().into_owned());
        command.path = "env".into();
    }
    command
        .args
        .insert(0, format!("{}=1", yinz_types::agent::AGENT_PANE_ENV));
}

// A peer pane id is meaningful only inside its owning session. Send one guarded request
// there, with the same submission identity on a retry after an uncertain reply.
fn prompt_peer(
    sockets: &std::path::Path,
    session: &yinz_types::internal_ids::SessionName,
    request: yinz_types::agent::control::AgentRequest,
) -> Result<yinz_types::agent::control::AgentResponse, String> {
    control_peer(
        sockets,
        session,
        request,
        std::time::Instant::now() + Duration::from_secs(32),
    )
}

/// `sockets` is the local socket dir the peer session listens under.
pub(crate) fn control_peer(
    sockets: &std::path::Path,
    session: &yinz_types::internal_ids::SessionName,
    request: yinz_types::agent::control::AgentRequest,
    deadline: std::time::Instant,
) -> Result<yinz_types::agent::control::AgentResponse, String> {
    use yinz_ipc::ipc::{ClientToServerMsg, IpcRecv, IpcSenderWithContext, ServerToClientMsg};
    let is_prompt = matches!(
        request,
        yinz_types::agent::control::AgentRequest::Prompt { .. }
            | yinz_types::agent::control::AgentRequest::WebPeerGuarded {
                action: yinz_types::agent::control::WebAgentAction::Prompt { .. },
                ..
            }
    );
    let uncertain = if is_prompt {
        "Prompt outcome unknown; inspect agent before retrying"
    } else {
        "Agent request outcome unknown; inspect agent before retrying"
    };
    let socket = yinz_ipc::consts::ipc_connect(&sockets.join(session.as_str()))
        .map_err(|e| format!("Cannot connect to agent session: {e}"))?;
    let mut sender = IpcSenderWithContext::<ClientToServerMsg>::new(socket);
    let mut receiver = sender
        .get_receiver::<ServerToClientMsg>()
        .map_err(|e| e.to_string())?;
    let result = (|| {
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        if remaining.is_zero() {
            return Err(uncertain.into());
        }
        sender
            .set_send_timeout(Some(remaining))
            .map_err(|e| e.to_string())?;
        sender
            .send_client_msg_until(ClientToServerMsg::AgentControl(request), deadline)
            .map_err(|e| format!("{uncertain}: {e}"))?;
        loop {
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            if remaining.is_zero() {
                break Err(uncertain.into());
            }
            receiver
                .set_recv_timeout(Some(remaining))
                .map_err(|e| format!("{uncertain}: {e}"))?;
            match receiver.recv_server_msg() {
                IpcRecv::Msg(ServerToClientMsg::AgentControl(response), _) => break Ok(response),
                IpcRecv::Msg(ServerToClientMsg::LogError { lines }, _) => {
                    break Err(lines.join("\n"))
                },
                IpcRecv::Msg(ServerToClientMsg::Exit { .. }, _) | IpcRecv::Eof => {
                    break Err(if is_prompt {
                        "Agent session disconnected; prompt outcome unknown".into()
                    } else {
                        "Agent session disconnected; request outcome unknown".into()
                    })
                },
                IpcRecv::Msg(_, _) => {},
                _ => break Err(uncertain.into()),
            }
        }
    })();
    let remaining = deadline.saturating_duration_since(std::time::Instant::now());
    if !remaining.is_zero() {
        sender
            .set_send_timeout(Some(remaining))
            .context("setting palette prompt cleanup timeout")
            .and_then(|()| sender.send_client_msg_until(ClientToServerMsg::ClientExited, deadline))
            .context("disconnecting palette prompt client")
            .non_fatal();
    }
    result
}

#[cfg(test)]
#[path = "unit/palette_agents.rs"]
mod tests;
