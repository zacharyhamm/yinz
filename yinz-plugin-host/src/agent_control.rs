//! Shared automation entry point. Waits run outside the plugin executor.
use super::agent_launch::{
    may_reuse, prepare_agent, project_rows, refuse_unusable_reuse, spawn_agent_prepared,
    AgentSpawnError, PreparedAgent,
};
use crate::{PaneId, PluginInstruction};
use project_data::store::{SessionRows, TabProject};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process;
use std::time::Duration;
use yinz_bus::command_palette::SavedProject;
use yinz_bus::pty::PtyInstruction;
use yinz_bus::screen::ScreenInstruction;
use yinz_bus::thread_bus::ThreadSenders;
use yinz_runtime::errors::prelude::*;
use yinz_storage::data_access::DataAccess;
use yinz_types::agent::control::{
    AgentOutcome, AgentRequest, AgentResponse, DirectoryIdentity, WebAgentAction, MAX_TIMEOUT_MS,
};
use yinz_types::agent::{AgentSpawnSpec, SpawnedAgent};
use yinz_types::data::{DataError, DataRows, SpawnAgentResponse};
use yinz_types::internal_ids::TabId;
use yinz_types::plugin_data::DataValue;

/// Launch an agent for a direct CLI request, using the same planner and checkout policy as plugins.
pub fn spawn_agent_for_cli(
    spec: AgentSpawnSpec,
    cwd: Option<PathBuf>,
    project: Option<String>,
    remote_host: Option<String>,
    client_id: crate::ClientId,
    senders: &ThreadSenders,
    data_access: &DataAccess,
) -> SpawnAgentResponse {
    spawn_agent_for_control(
        yinz_types::agent::control::AgentPlacement::Automatic,
        spec,
        cwd,
        project,
        remote_host,
        client_id,
        senders,
        data_access,
    )
    .map_err(|error| error.to_string())
}

/// The session's paths, for an agent launch that installs reporting or checks Bubblewrap.
pub(super) fn session_paths(
    senders: &ThreadSenders,
) -> Result<std::sync::Arc<yinz_runtime::RuntimePaths>, AgentSpawnError> {
    senders
        .context()
        .map(|context| context.paths.clone())
        .map_err(|error| format!("{error:#}").into())
}

pub(super) fn spawn_agent_for_control(
    placement: yinz_types::agent::control::AgentPlacement,
    spec: AgentSpawnSpec,
    cwd: Option<PathBuf>,
    project: Option<String>,
    remote_host: Option<String>,
    client_id: crate::ClientId,
    senders: &ThreadSenders,
    data_access: &DataAccess,
) -> Result<SpawnedAgent, AgentSpawnError> {
    spawn_agent_prepared(
        placement,
        None,
        spec,
        client_id,
        senders,
        data_access,
        None,
        |spec| {
            prepare_automation_agent(
                &*session_paths(senders)?,
                spec,
                cwd,
                project,
                remote_host,
                data_access,
                &senders.session.current(),
            )
        },
    )
}

pub(super) fn web_control_timeout(action: &WebAgentAction) -> Duration {
    // History polls also need time to read the supervisor and return the archive.
    if matches!(action, WebAgentAction::QuestionOwner { .. }) {
        Duration::from_secs(2)
    } else {
        Duration::from_secs(32)
    }
}

pub fn control_agent(
    mut request: AgentRequest,
    client: crate::ClientId,
    senders: &ThreadSenders,
    data: &DataAccess,
) -> AgentResponse {
    // Establish the retry identity before routing: the screen may accept the prompt even
    // when its reply never arrives, so a caller must still be able to retrieve that turn.
    let submission_id = match &mut request {
        AgentRequest::Prompt { submission_id, .. } => Some(
            submission_id
                .get_or_insert_with(|| uuid::Uuid::new_v4().to_string())
                .clone(),
        ),
        AgentRequest::WaitTurn { submission_id, .. } => Some(submission_id.clone()),
        AgentRequest::WebGuarded { action, .. } | AgentRequest::WebPeerGuarded { action, .. } => {
            action.submission_id().map(str::to_owned)
        },
        _ => None,
    };
    let result = (|| -> Result<AgentResponse, String> {
        let request = match request {
            AgentRequest::Launch { launch_id, request } => {
                return Ok(super::launch_transaction::launch(
                    launch_id, request, client, senders, data,
                ))
            },
            AgentRequest::LaunchStatus { launch_id } => {
                return Ok(super::launch_transaction::status(&launch_id, senders, data))
            },
            AgentRequest::Spawn {
                spec,
                cwd,
                project,
                remote_host,
                placement,
            } => {
                let mut spec = spec;
                if let Err(error) = validate_automation_spec(&mut spec) {
                    return Ok(error.into_response());
                }
                return Ok(super::launch_transaction::launch(
                    format!(
                        "{}.{}",
                        yinz_bus::agent_launch::server_instance(),
                        uuid::Uuid::new_v4()
                    ),
                    yinz_types::agent::launch::LaunchRequest {
                        placement,
                        spec,
                        cwd,
                        project,
                        remote_host,
                        new_project: None,
                        metadata: Default::default(),
                    },
                    client,
                    senders,
                    data,
                ));
            },
            AgentRequest::SpawnNewProject {
                name,
                destination,
                spec,
                placement,
            } => {
                return Ok(spawn_new_project(
                    name,
                    destination,
                    None,
                    spec,
                    placement,
                    client,
                    senders,
                    data,
                ));
            },
            request => request,
        };
        let request = match request {
            AgentRequest::CreateProject {
                name,
                destination,
                parent,
            } => {
                let SavedProject { name, root, .. } =
                    create_project(&name, &destination, parent, senders, data)?;
                let mut response = AgentResponse::new(AgentOutcome::Ok);
                response.project = Some(yinz_types::agent::control::CreatedProject { name, root });
                return Ok(response);
            },
            AgentRequest::Usage { provider } => {
                let mut response = AgentResponse::new(AgentOutcome::Ok);
                response.usage = Some(crate::provider_usage::collect(&provider));
                return Ok(response);
            },
            request => request,
        };
        let timeout = match &request {
            AgentRequest::Prompt { timeout_ms, .. }
            | AgentRequest::Wait { timeout_ms, .. }
            | AgentRequest::WaitTurn { timeout_ms, .. } => {
                Duration::from_millis((*timeout_ms).min(MAX_TIMEOUT_MS) + 2000)
            },
            AgentRequest::WebGuarded { action, .. }
            | AgentRequest::WebPeerGuarded { action, .. } => web_control_timeout(action),
            _ => Duration::from_secs(32),
        };
        let project = match &request {
            AgentRequest::List { project } => project.clone(),
            _ => None,
        };
        let (reply, receiver) = std::sync::mpsc::channel();
        senders
            .send_to_screen(ScreenInstruction::AgentControlReply(request, reply))
            .map_err(|e| format!("cannot route agent request: {e:#}"))?;
        let mut response = match receiver.recv_timeout(timeout) {
            Ok(response) => response,
            Err(error) => {
                let mut response = AgentResponse::new(AgentOutcome::TimedOut);
                response.message = Some(format!(
                    "agent request outcome unknown; inspect before retrying: {error}"
                ));
                return Ok(response);
            },
        };
        if let Some(project) = project {
            let session = session_rows(senders)?;
            let pending = filter_project(&mut response, &project, data, &session, |pane, cwd| {
                pane_git_probe(senders, pane, cwd)
            })?;
            if pending {
                return Err(
                    "project membership is incomplete; retry after project probes finish".into(),
                );
            }
        }
        Ok(response)
    })();
    let mut response = result.unwrap_or_else(|error| {
        let mut response = AgentResponse::new(AgentOutcome::Rejected);
        response.message = Some(error);
        response
    });
    if response.submission_id.is_none() {
        response.submission_id = submission_id;
    }
    response
}

fn pane_git_probe(
    senders: &ThreadSenders,
    pane_id: PaneId,
    cwd: &str,
) -> yinz_types::data::GetPaneGitProbeResponse {
    let (reply, receiver) = crossbeam::channel::bounded(1);
    if let Err(error) = senders.send_to_pty(PtyInstruction::GetPaneGitProbe {
        pane_id,
        cwd: cwd.to_owned(),
        refresh_token: None,
        response_channel: reply,
    }) {
        return yinz_types::data::GetPaneGitProbeResponse::Err(error.to_string());
    }
    receiver
        .recv_timeout(std::time::Duration::from_secs(5))
        .unwrap_or_else(|error| yinz_types::data::GetPaneGitProbeResponse::Err(error.to_string()))
}

pub(crate) fn agent_event_projects(
    agents: Vec<yinz_types::agent::control::AgentStatus>,
    projects: Vec<String>,
    data: &DataAccess,
    senders: &ThreadSenders,
) -> yinz_bus::screen::AgentEventProjectMemberships {
    let session = session_rows(senders);
    let members = |project: &str| {
        let session = session.as_ref().map_err(String::clone)?;
        let mut response = AgentResponse::new(AgentOutcome::Ok);
        response.agents = agents.clone();
        let pending = filter_project(&mut response, project, data, session, |pane, cwd| {
            pane_git_probe(senders, pane, cwd)
        })?;
        Ok((!pending).then(|| {
            response
                .agents
                .into_iter()
                .map(|agent| agent.pane_id)
                .collect()
        }))
    };
    projects
        .into_iter()
        .map(|project| {
            let members = members(&project);
            (project, members)
        })
        .collect()
}

pub(super) fn projects(data: &DataAccess) -> Result<DataRows, String> {
    match project_rows(data) {
        Err(DataError::UnknownEntity(_)) => Ok(Default::default()),
        result => complete_projects(result.map_err(|error| error.to_string())?),
    }
}

fn complete_projects(rows: DataRows) -> Result<DataRows, String> {
    if rows.truncated {
        Err("project registry is incomplete".into())
    } else {
        Ok(rows)
    }
}

/// The project store plugin may be disabled. Only writers create the missing entity.
fn projects_for_write(data: &DataAccess) -> Result<DataRows, String> {
    use project_data::store::{project_def, SHARED};

    let rows = match project_rows(data) {
        Err(DataError::UnknownEntity(_)) => data
            .plugin_data()
            .define_entity(SHARED, "yinz:project-store", &project_def(), false)
            // Another server may have registered projects while the table was missing.
            .and_then(|_| project_rows(data)),
        result => result,
    };
    complete_projects(rows.map_err(|error| format!("project registry unavailable: {error}"))?)
}

pub(super) fn finish_spawn(
    result: Result<SpawnedAgent, AgentSpawnError>,
    senders: &ThreadSenders,
) -> AgentResponse {
    let mut spawned = match result {
        Ok(spawned) => spawned,
        Err(error) => return error.into_response(),
    };
    if spawned.reused {
        spawned.occupied_by = occupants(senders, &spawned);
    }
    let mut response = register_spawned_agent(senders, spawned);
    if response.message.is_none() {
        response.message = response.spawned.as_ref().and_then(spawn_notes);
    }
    response
}

pub(super) fn spawn_new_project(
    name: String,
    destination: PathBuf,
    parent: Option<DirectoryIdentity>,
    spec: AgentSpawnSpec,
    placement: yinz_types::agent::control::AgentPlacement,
    client: crate::ClientId,
    senders: &ThreadSenders,
    data: &DataAccess,
) -> AgentResponse {
    use super::launch_transaction::{launch_with_prepare, Preparation};
    // Preserve the parent the user confirmed across the wait for pane placement.
    let prepare: Option<Preparation<'_>> = parent.map(|parent| {
        let (name, destination) = (name.clone(), destination.clone());
        Box::new(move |spec: &mut AgentSpawnSpec| {
            prepare_new_project_agent(spec, &name, &destination, Some(parent), senders, data)
        }) as Preparation<'_>
    });
    launch_with_prepare(
        format!(
            "{}.{}",
            yinz_bus::agent_launch::server_instance(),
            uuid::Uuid::new_v4()
        ),
        yinz_types::agent::launch::LaunchRequest {
            placement,
            spec,
            cwd: None,
            project: None,
            remote_host: None,
            new_project: Some((name, destination)),
            metadata: Default::default(),
        },
        client,
        senders,
        data,
        super::agent_launch::OpeningPromptPolicy::Reject,
        None,
        None,
        prepare,
    )
}

pub(super) fn prepare_new_project_agent(
    spec: &mut AgentSpawnSpec,
    name: &str,
    destination: &std::path::Path,
    parent: Option<DirectoryIdentity>,
    senders: &ThreadSenders,
    data: &DataAccess,
) -> Result<PreparedAgent, AgentSpawnError> {
    if spec.branch.is_some()
        || spec.base.is_some()
        || spec.worktree.is_some()
        || spec.worktree_dir.is_some()
        || spec.reuse.is_some()
        || spec.resume.is_some()
    {
        return Err(
            "new project cannot use branch, base, worktree, reuse or resume options".into(),
        );
    }
    validate_automation_spec(spec)?;
    let plan = plan_new_project(name, destination, parent, data)?;
    let paths = session_paths(senders)?;
    if spec.bubblewrap {
        let environment =
            yinz_config::project_config::bubblewrap::Environment::at_root(&plan.root, &paths);
        environment
            .preflight()
            .map_err(|error| format!("{error:#}"))?;
        environment
            .validate_spawn_env(&spec.env)
            .map_err(|error| format!("{error:#}"))?;
    }
    let mut progress = NewProjectProgress::default();
    let result = materialize_new_project(plan, senders, data, &mut progress);
    let mut retained = |mut error: AgentSpawnError| {
        if let Some(root) = progress.retained.take() {
            error
                .response
                .launch_resources
                .get_or_insert_with(Default::default)
                .cwd = Some(root);
        }
        error
    };
    let root = result
        .map_err(AgentSpawnError::from)
        .map_err(&mut retained)?
        .root;
    // Creating a new project explicitly selects its main checkout.
    spec.allow_outside_worktree = Some(true);
    let mut prepared = prepare_automation_agent(
        &paths,
        spec,
        Some(root.clone()),
        None,
        None,
        data,
        &senders.session.current(),
    )
    .map_err(retained)?;
    prepared.git.push(yinz_types::agent::launch::GitResource {
        kind: yinz_types::agent::launch::GitResourceKind::ProjectDirectory,
        ownership: yinz_types::agent::launch::ResourceOwnership::Created,
        path: root,
        branch: None,
    });
    Ok(prepared)
}

/// A new project that has passed every check that can run before touching disk.
struct NewProjectPlan {
    name: String,
    root: PathBuf,
    /// The directory every check was made against. Creation goes through this handle, so it
    /// cannot land in a directory that replaced the path.
    parent: Directory,
    mutations: Vec<yinz_types::plugin_data::Mutation>,
}

/// An open directory and the canonical path it was opened at.
pub(super) struct Directory {
    path: PathBuf,
    handle: std::fs::File,
    identity: DirectoryIdentity,
}

impl Directory {
    pub(super) fn project(path: &std::path::Path) -> Result<Self, String> {
        let root = path
            .canonicalize()
            .map_err(|error| format!("Resolve project folder: {error}"))?;
        Self::open(root).map_err(|error| format!("Open project folder: {error}"))
    }

    pub(super) fn saved(self, name: String) -> SavedProject {
        SavedProject {
            name,
            root: self.path,
            directory: self.handle.into(),
        }
    }

    pub(super) fn matches(&self, project: &SavedProject) -> bool {
        self.path == project.root && self.matches_handle(&project.directory)
    }

    pub(super) fn matches_handle(&self, handle: &std::fs::File) -> bool {
        handle
            .metadata()
            .is_ok_and(|m| directory_identity(&m) == self.identity)
    }

    pub(super) fn identity(&self) -> DirectoryIdentity {
        self.identity
    }

    pub(super) fn into_handle(self) -> std::sync::Arc<std::fs::File> {
        self.handle.into()
    }

    /// Only the last path component is checked for a symlink: pass a canonical path.
    fn open(path: PathBuf) -> std::io::Result<Self> {
        use std::os::unix::fs::OpenOptionsExt;

        let handle = std::fs::File::options()
            .read(true)
            .custom_flags(DIRECTORY_FLAGS.bits())
            .open(&path)?;
        Self::new(path, handle)
    }

    fn new(path: PathBuf, handle: std::fs::File) -> std::io::Result<Self> {
        let identity = directory_identity(&handle.metadata()?);
        Ok(Self {
            path,
            handle,
            identity,
        })
    }

    /// Create a child through the handle and open it without following a symlink.
    fn create_child(&self, root: PathBuf) -> std::io::Result<Self> {
        use nix::{fcntl, sys::stat};

        let name = root
            .file_name()
            .ok_or(std::io::ErrorKind::InvalidInput)?
            .to_owned();
        stat::mkdirat(
            &self.handle,
            name.as_os_str(),
            stat::Mode::from_bits_truncate(0o777),
        )?;
        let child = fcntl::openat(
            &self.handle,
            name.as_os_str(),
            DIRECTORY_FLAGS | fcntl::OFlag::O_CLOEXEC,
            stat::Mode::empty(),
        )?;
        Self::new(root, child.into())
    }

    /// Whether the recorded path still names this directory.
    pub(super) fn is_current(&self) -> bool {
        std::fs::symlink_metadata(&self.path)
            .is_ok_and(|metadata| directory_identity(&metadata) == self.identity)
    }
}

/// Linux can use a directory the server may enter but not list, as `create_dir` can.
#[cfg(target_os = "linux")]
const DIRECTORY_FLAGS: nix::fcntl::OFlag = nix::fcntl::OFlag::O_DIRECTORY
    .union(nix::fcntl::OFlag::O_NOFOLLOW)
    .union(nix::fcntl::OFlag::O_PATH);
#[cfg(not(target_os = "linux"))]
const DIRECTORY_FLAGS: nix::fcntl::OFlag =
    nix::fcntl::OFlag::O_DIRECTORY.union(nix::fcntl::OFlag::O_NOFOLLOW);

fn directory_identity(metadata: &std::fs::Metadata) -> DirectoryIdentity {
    use std::os::unix::fs::MetadataExt;

    // macOS has a signed 32-bit device number. Rust sign-extends it and `stat` prints it unsigned.
    #[cfg(target_os = "macos")]
    let device = u64::from(metadata.dev() as u32);
    #[cfg(not(target_os = "macos"))]
    let device = metadata.dev();
    DirectoryIdentity {
        device,
        inode: metadata.ino(),
    }
}

/// How far creation got, so a later failure can report what it left behind.
#[derive(Default)]
struct NewProjectProgress {
    retained: Option<PathBuf>,
    registered: bool,
}

const PARENT_REPLACED: &str =
    "the parent folder was replaced after it was checked; nothing was created";

pub(super) fn new_project_destination(
    destination: &std::path::Path,
) -> Result<(PathBuf, Directory), String> {
    if !destination.is_absolute() {
        return Err("new project destination must be absolute".into());
    }
    let parent = destination
        .parent()
        .ok_or("destination must have a parent")?
        .canonicalize()
        .map_err(|error| format!("resolve destination parent: {error}"))?;
    let parent =
        Directory::open(parent).map_err(|error| format!("open destination parent: {error}"))?;
    let root = parent.path.join(
        destination
            .file_name()
            .ok_or("destination must name a new directory")?,
    );
    Ok((root, parent))
}

fn plan_new_project(
    name: &str,
    destination: &std::path::Path,
    expected_parent: Option<DirectoryIdentity>,
    data: &DataAccess,
) -> Result<NewProjectPlan, String> {
    let (root, parent) = new_project_destination(destination)?;
    if expected_parent.is_some_and(|expected| expected != parent.identity) {
        return Err(PARENT_REPLACED.into());
    }
    let root_text = root.to_str().ok_or("project destination must be UTF-8")?;
    let project = project_data::projects::validate(name, root_text)?;
    let rows = projects_for_write(data)?;
    if rows
        .rows
        .iter()
        .any(|row| rows.get(row, "name") == Some(&DataValue::Text(project.name.clone())))
    {
        return Err(format!("project {} already exists", project.name));
    }
    if rows
        .rows
        .iter()
        .any(|row| rows.get(row, "root") == Some(&DataValue::Text(project.root.clone())))
    {
        return Err("project root is already registered".into());
    }
    let (_, mutations) =
        project_data::projects::plan_remember(&rows, &project.name, Some(&project.root), None)?;
    check_new_directory(&root)?;
    Ok(NewProjectPlan {
        name: project.name,
        root,
        parent,
        mutations,
    })
}

pub(super) fn check_new_directory(root: &std::path::Path) -> Result<(), String> {
    match std::fs::symlink_metadata(root) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Ok(_) => Err("project destination already exists".into()),
        Err(error) => Err(format!("inspect project destination: {error}")),
    }
}

fn materialize_new_project(
    plan: NewProjectPlan,
    senders: &ThreadSenders,
    data: &DataAccess,
    progress: &mut NewProjectProgress,
) -> Result<SavedProject, String> {
    use std::os::{fd::AsRawFd, unix::process::CommandExt};

    if !plan.parent.is_current() {
        return Err(PARENT_REPLACED.into());
    }
    let child = plan
        .parent
        .create_child(plan.root.clone())
        .map_err(|error| format!("create project directory: {error}"))?;
    progress.retained = Some(plan.root.clone());
    let mut git = process::Command::new("git");
    git.args(["init", "--initial-branch=main", "--template="])
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_COMMON_DIR")
        .env_remove("PWD");
    let directory = child.handle.as_raw_fd();
    // SAFETY: the hook only calls fchdir and reads errno, which are async-signal-safe, and
    // `child` keeps the descriptor open until the command has finished.
    unsafe {
        git.pre_exec(move || {
            if libc::fchdir(directory) == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let output = git
        .output()
        .map_err(|error| format!("initialize project repository: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "initialize project repository: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    if !plan.parent.is_current() || !child.is_current() {
        return Err(
            "the project's folder was moved or replaced while it was being created, so it was not registered"
                .into(),
        );
    }
    save_project(&plan.mutations, senders, data)
        .map_err(|error| format!("register new project: {error}"))?;
    progress.registered = true;
    Ok(child.saved(plan.name))
}

fn save_project(
    mutations: &[yinz_types::plugin_data::Mutation],
    senders: &ThreadSenders,
    data: &DataAccess,
) -> Result<(), String> {
    let outcome = data
        .plugin_data()
        .apply(project_data::store::SHARED, mutations)
        .map_err(|error| error.to_string())?;
    senders
        .send_to_plugin(PluginInstruction::RefreshDataWatches {
            namespace: project_data::store::SHARED.into(),
            entities: outcome.touched_entities,
        })
        .non_fatal();
    Ok(())
}

/// Keep the registry identity and checkout defaults when making a discovered project permanent.
pub(super) fn adopt_project(
    name: &str,
    path: &std::path::Path,
    senders: &ThreadSenders,
    data: &DataAccess,
) -> Result<SavedProject, String> {
    use project_data::projects::{from_rows, plan_adopt, validate};

    let directory = Directory::project(path)?;
    let root = directory
        .path
        .to_str()
        .ok_or("Project path must be UTF-8")?;
    let rows = projects_for_write(data)?;
    let registry = from_rows(&rows);
    let mut matching = registry.values().filter(|project| {
        project.root == root
            || std::fs::canonicalize(&project.root).is_ok_and(|path| path == directory.path)
    });
    let existing = matching.next();
    if matching.next().is_some() {
        return Err(
            "Multiple projects already use this folder. Select one from the project list.".into(),
        );
    }
    let name = match (name.trim(), existing) {
        ("", Some(saved)) => &saved.name,
        ("", None) => directory
            .path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or("Enter a project name for this folder")?
            .trim(),
        (name, _) => name,
    };
    if let Some(other) = registry.get(name)
        && existing.is_none_or(|saved| saved.name != name)
    {
        return Err(format!(
            "Project {name} is already registered at {}",
            other.root
        ));
    }
    let project = match existing {
        Some(saved) if saved.name == name => {
            let mut project = saved.clone();
            project.discovered = false;
            project
        },
        Some(saved) if !saved.discovered => {
            return Err(format!(
                "This folder is already registered as {}",
                saved.name
            ));
        },
        Some(saved) => validate(name, &saved.root)?,
        None => validate(name, root)?,
    };
    let (adopted, mutations) = plan_adopt(&rows, project)?;
    if !directory.is_current() {
        return Err("The project folder changed. Select it again.".into());
    }
    save_project(&mutations, senders, data)
        .map_err(|error| format!("Register project: {error}"))?;
    Ok(directory.saved(adopted.project.name))
}

/// Creates a registered project without launching anything in it.
///
/// Returns the registered name, resolved root and its identity. `parent` is the directory the caller
/// validated; without it, the directory found here is used throughout.
pub(crate) fn create_project(
    name: &str,
    destination: &std::path::Path,
    parent: Option<DirectoryIdentity>,
    senders: &ThreadSenders,
    data: &DataAccess,
) -> Result<SavedProject, String> {
    let plan = plan_new_project(name, destination, parent, data)?;
    let mut progress = NewProjectProgress::default();
    materialize_new_project(plan, senders, data, &mut progress).map_err(|error| {
        match progress.retained {
            Some(root) => format!("{error}; retained project directory {}", root.display()),
            None => error,
        }
    })
}

/// Where the rows of this server's session are.
fn session_rows(senders: &ThreadSenders) -> Result<SessionRows, String> {
    let context = senders.context().map_err(|error| format!("{error:#}"))?;
    Ok(SessionRows {
        host_id: context.host_id.clone(),
        incarnation: senders.session.incarnation(),
    })
}

fn tab_projects(
    session: &SessionRows,
    data: &DataAccess,
) -> Result<BTreeMap<TabId, TabProject>, String> {
    let stored = session.read_tab_projects(|request| {
        match data
            .plugin_data()
            .fetch(project_data::store::SHARED, &request)
        {
            Ok(rows) if !rows.truncated => Ok(rows),
            Ok(_) => Err("project assignments are incomplete".to_owned()),
            Err(DataError::UnknownEntity(_)) => Ok(Default::default()),
            Err(error) => Err(error.to_string()),
        }
    })?;
    Ok(stored.merged())
}

/// Keep the agents of this server's session that belong to the project.
///
/// Returns whether any required local or remote probe is still pending.
fn filter_project(
    response: &mut AgentResponse,
    name: &str,
    data: &DataAccess,
    session: &SessionRows,
    mut probe_of: impl FnMut(PaneId, &str) -> yinz_types::data::GetPaneGitProbeResponse,
) -> Result<bool, String> {
    let rows = projects(data)?;
    let registry = project_data::projects::from_rows(&rows);
    let project = registry
        .get(name)
        .ok_or("unknown project; use project-list")?;
    let ids = project_data::projects::row_ids(&rows);
    let project_id = ids.get(name).ok_or("project has no identity")?;
    let assignments = if response.agents.iter().any(|status| status.tab_id.is_some()) {
        tab_projects(session, data)?
    } else {
        BTreeMap::new()
    };
    let mut pending = false;
    let probed = crate::project_provider::snapshot();
    response.agents.retain(|status| {
        if let Some(assigned) = status.tab_id.and_then(|tab| assignments.get(&tab)) {
            return assigned.project_id == project_id.get()
                || project
                    .replaced_ids
                    .iter()
                    .any(|old| assigned.project_id == old.get());
        }
        let cwd = match &status.target {
            yinz_types::command::PaneTarget::Ssh { host } => {
                let Some(cwd) = status.cwd.as_deref() else {
                    return false;
                };
                let probe = match probe_of(status.pane_id, cwd) {
                    yinz_types::data::GetPaneGitProbeResponse::Ok(probe) => probe,
                    yinz_types::data::GetPaneGitProbeResponse::Pending
                    | yinz_types::data::GetPaneGitProbeResponse::Err(_) => {
                        pending = true;
                        return false;
                    },
                };
                if probe.host != *host || probe.cwd != cwd {
                    return false;
                }
                let project_data::git_probe::ProbeOutcome::Checkout(mut repository) =
                    project_data::git_probe::repository(
                        probe.exit_code,
                        &probe.metadata,
                        &probe.config,
                    )
                else {
                    return false;
                };
                repository.host = Some(probe.host);
                return project_data::projects::for_repository(&registry, &repository)
                    .is_some_and(|owner| owner.name == project.name);
            },
            _ => status.cwd.as_deref(),
        };
        cwd.is_some_and(|cwd| {
            let location = project_data::location::Location::local(cwd);
            let owner = project_data::projects::registered_for_cwd(&probed, &registry, &location);
            if !probed.contains_key(&location) && owner.is_none() {
                pending = true;
            }
            owner.is_some_and(|owner| owner.name == project.name)
        })
    });
    Ok(pending)
}

fn validate_automation_spec(spec: &mut AgentSpawnSpec) -> Result<(), AgentSpawnError> {
    let guidance = || {
        let kinds = yinz_types::agent::KINDS
            .iter()
            .map(|kind| (*kind).to_owned())
            .chain(
                yinz_types::agent::provider::providers()
                    .into_iter()
                    .map(|provider| provider.kind),
            )
            .collect::<Vec<_>>();
        format!("Use --kind with a recognized kind: {}. Alternatively, use --file PATH (or --file - for stdin) with a JSON object containing a recognized executable in command and optional args.", kinds.join(", "))
    };
    if [&spec.kind, &spec.command]
        .iter()
        .all(|value| value.as_deref().is_none_or(|value| value.trim().is_empty()))
    {
        return Err(format!("agent spawn requires a kind or command. {}", guidance()).into());
    }
    let (command, _) = yinz_agent_runtime::launch::plan(spec)?;
    if yinz_types::agent::kind_from_program_and_args(&command.path, &command.args).is_none() {
        return Err(format!(
            "agent spawn requires a recognized agent command. {}",
            guidance()
        )
        .into());
    }
    spec.env
        .insert(yinz_types::agent::AGENT_PANE_ENV.into(), "1".into());
    Ok(())
}

pub(super) fn prepare_automation_agent(
    paths: &yinz_runtime::RuntimePaths,
    spec: &mut AgentSpawnSpec,
    cwd: Option<PathBuf>,
    project: Option<String>,
    remote_host: Option<String>,
    data: &DataAccess,
    session_name: &yinz_types::internal_ids::SessionName,
) -> Result<PreparedAgent, AgentSpawnError> {
    if spec.bubblewrap && remote_host.is_some() {
        return Err("Bubblewrap cannot be combined with SSH".into());
    }
    validate_automation_spec(spec)?;
    if let Some(host) = remote_host {
        if project.is_some()
            || spec.branch.is_some()
            || spec.base.is_some()
            || spec.worktree_dir.is_some()
            || spec.worktree.is_some()
        {
            return Err("SSH agents use an existing remote checkout: pass cwd without project, branch or worktree options".into());
        }
        if spec.allow_outside_worktree != Some(true) {
            return Err("the local worktree guard cannot inspect SSH paths; verify the remote worktree and explicitly allow outside worktree".into());
        }
        let cwd = cwd
            .filter(|cwd| cwd.is_absolute())
            .ok_or("SSH cwd must be absolute")?;
        let mut command = yinz_agent_runtime::launch::plan(spec)?.0;
        // SSH uses the remote installation, never the local extension placeholder.
        yinz_agent_runtime::pi::strip_extension(&mut command.args);
        command.target = yinz_types::command::PaneTarget::ssh(&host)?;
        command.cwd = Some(cwd.clone());
        return Ok(PreparedAgent {
            git: Vec::new(),
            command,
            cwd,
            branch: None,
            requested_branch: None,
            reused: false,
        });
    }
    let source = automation_source(spec, cwd, project, data)?;
    prepare_agent(paths, spec, source, None, data, session_name)
}

/// Refuse a launch that would join a checkout no agent can work in, before a pane is reserved
/// for it. The preparation reports every other problem.
pub(super) fn refuse_unusable_automation_reuse(
    request: &yinz_types::agent::launch::LaunchRequest,
    data: &DataAccess,
) -> Result<(), String> {
    let mut spec = request.spec.clone();
    if !may_reuse(&spec)
        || request.new_project.is_some()
        || request.remote_host.is_some()
        || validate_automation_spec(&mut spec).is_err()
    {
        return Ok(());
    }
    let (cwd, project) = (request.cwd.clone(), request.project.clone());
    match automation_source(&mut spec, cwd, project, data) {
        Ok(source) => refuse_unusable_reuse(&spec, &source, data, yinz_agent_runtime::launch::plan),
        Err(_) => Ok(()),
    }
}

/// The folder that a local automation launch starts from. A named project also supplies its
/// worktree directory.
fn automation_source(
    spec: &mut AgentSpawnSpec,
    cwd: Option<PathBuf>,
    project: Option<String>,
    data: &DataAccess,
) -> Result<PathBuf, AgentSpawnError> {
    let registry = project
        .as_ref()
        .map(|_| projects(data).map(|rows| project_data::projects::from_rows(&rows)))
        .transpose()?;
    let project = project
        .as_ref()
        .map(|name| {
            registry
                .as_ref()
                .and_then(|r| r.get(name))
                .ok_or("unknown project; use project-list")
        })
        .transpose()?;
    let cwd = cwd
        .map(|cwd| {
            cwd.canonicalize()
                .map_err(|e| format!("cannot resolve agent directory: {e}"))
        })
        .transpose()?;
    if let (Some(project), Some(cwd)) = (project, &cwd) {
        let root = PathBuf::from(&project.root)
            .canonicalize()
            .map_err(|e| format!("cannot resolve project directory: {e}"))?;
        if !cwd.starts_with(root) {
            return Err(format!("cwd must be inside project {}", project.name).into());
        }
    }
    if spec.worktree_dir.is_none() && spec.branch.is_some() && spec.worktree != Some(false) {
        spec.worktree_dir = project.and_then(|p| p.worktree_dir.clone());
    }
    let cwd = match cwd {
        Some(cwd) => Some(cwd),
        None => project
            .map(|p| {
                PathBuf::from(&p.root)
                    .canonicalize()
                    .map_err(|e| format!("cannot resolve project directory: {e}"))
            })
            .transpose()?,
    };
    let source = cwd.unwrap_or_else(|| PathBuf::from("/"));
    if !source.is_dir() {
        return Err("agent cwd is not a directory".into());
    }
    Ok(source)
}

/// Other live agents whose folder is the one a reused worktree put this agent in.
/// Best effort: a screen that does not answer leaves the list empty rather than failing a
/// spawn whose pane already exists.
pub(super) fn occupants(senders: &ThreadSenders, spawned: &SpawnedAgent) -> Vec<PaneId> {
    let Some(cwd) = spawned.cwd.as_deref() else {
        return Vec::new();
    };
    let resolve = |path: &std::path::Path| path.canonicalize().unwrap_or_else(|_| path.to_owned());
    let cwd = resolve(cwd);
    let (reply, receiver) = std::sync::mpsc::channel();
    if senders
        .send_to_screen(ScreenInstruction::AgentControlReply(
            AgentRequest::List { project: None },
            reply,
        ))
        .is_err()
    {
        return Vec::new();
    }
    let Ok(listing) = receiver.recv_timeout(std::time::Duration::from_secs(5)) else {
        return Vec::new();
    };
    listing
        .agents
        .into_iter()
        .filter(|status| status.pane_id != spawned.pane_id)
        .filter(|status| {
            status
                .cwd
                .as_deref()
                .is_some_and(|other| resolve(std::path::Path::new(other)) == cwd)
        })
        .map(|status| status.pane_id)
        .collect()
}

/// What a spawn did that the caller did not literally ask for, in one line.
pub(super) fn spawn_notes(spawned: &SpawnedAgent) -> Option<String> {
    let mut notes = Vec::new();
    if let (Some(requested), Some(branch)) = (&spawned.requested_branch, &spawned.branch) {
        notes.push(if spawned.reused {
            format!("requested branch {requested}; the reused worktree holds {branch}")
        } else {
            format!("branch {requested} was taken; created {branch}")
        });
    }
    if !spawned.occupied_by.is_empty() {
        let panes: Vec<String> = spawned
            .occupied_by
            .iter()
            .map(ToString::to_string)
            .collect();
        notes.push(format!(
            "warning: this worktree is already used by {}; agents sharing a checkout can overwrite each other's changes",
            panes.join(", ")
        ));
    } else if spawned.reused {
        notes.push("reused an existing worktree".to_owned());
    }
    (!notes.is_empty()).then(|| notes.join("; "))
}

pub(super) fn register_spawned_agent(
    senders: &ThreadSenders,
    spawned: SpawnedAgent,
) -> AgentResponse {
    let mut response = AgentResponse::new(AgentOutcome::Ok);
    let (reply, receiver) = std::sync::mpsc::channel();
    let registered = senders
        .send_to_screen(ScreenInstruction::RegisterAgentLaunch {
            spawned: spawned.clone(),
            reply,
        })
        .is_ok()
        && receiver
            .recv_timeout(std::time::Duration::from_secs(30))
            .unwrap_or(false);
    let gate = match spawned.pane_id {
        PaneId::Terminal(terminal) => senders.launches.gate(terminal),
        _ => None,
    };
    let registered = registered || gate.as_ref().is_some_and(|gate| gate.snapshot().registered);
    if !registered && let Some(gate) = &gate {
        gate.revoke(yinz_types::agent::launch::LaunchReason::RegistrationFailed);
    }
    if !registered {
        response.outcome = AgentOutcome::Failed;
        response.message =
            Some("agent pane was created but launch registration was not acknowledged".into());
    }
    response.spawned = Some(spawned);
    response
}

#[cfg(test)]
#[path = "unit/agent_control.rs"]
mod tests;
