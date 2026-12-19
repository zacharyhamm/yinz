//! Project setup for a Configuration form that owns input, rendering and pane lifetime.

use crate::file_finder::{host_path, join, leaf};
use project_data::{projects, store};
use serde_json::Value;
use std::{
    cell::RefCell,
    path::Path,
    rc::Rc,
    sync::atomic::{AtomicU64, Ordering},
};
use yinz_errors::prelude::*;
use yinz_plugin_sdk::{
    protocol::LaunchReply,
    types::{
        agent::{
            control::{AgentOutcome, AgentRequest, CreatedProject, DirectoryIdentity},
            launch::{options::offered, LaunchOutcome, LaunchReceipt, ProcessState},
            provider::with_snapshot,
            AgentSpawnSpec,
        },
        data::{EventType, FileToOpen, PaneId},
        internal_ids::{DataRevision, DataRowId, TerminalId},
        pick::{PickKind, PickOptions},
        plugin_data::{ApplyReport, DataRows, DataValue, Mutation, Pred, REV_ABSENT},
    },
    Actor, CommandResult, Error, Event, Host, PluginCommand as Command, TaskId, TypedReply,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    #[default]
    Existing,
    Create,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Draft {
    pub directory: String,
    pub name: String,
    pub folder: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Editing,
    Browsing,
    Pending,
    LaunchChoice,
    LaunchUnconfirmed,
    Closed,
}

#[derive(Debug, PartialEq, Eq)]
pub struct View {
    pub mode: Mode,
    pub draft: Draft,
    pub phase: Phase,
    pub status: String,
    /// A creation was sent and can still finish after the wizard closes. `status` says where
    /// to look for the result.
    pub creating: bool,
    pub project: Option<CreatedProject>,
    pub providers: Vec<String>,
}

pub enum Action {
    Select(Mode),
    Edit(Draft),
    Browse,
    CancelDirectoryWork,
    Submit,
    OpenTerminal,
    LaunchAgent(String),
    Finish,
    Skip,
}

/// Run on the same local host as the project registry. Route events through
/// `update` and call `unload` when the embedding plugin unloads.
pub struct Wizard(pub(crate) Rc<RefCell<State>>);

impl Wizard {
    pub fn start(host: &mut Host<'_>) -> Result<Self> {
        static NEXT_WIZARD: AtomicU64 = AtomicU64::new(0);
        let ids = host.get_plugin_ids().context("read the starting folder")?;
        host.command(Command::Subscribe(
            [
                EventType::BeforeClose,
                EventType::HostFolderChanged,
                EventType::FailedToChangeHostFolder,
            ]
            .into(),
        ))
        .context("subscribe to project setup events")?;
        // GetPluginIds uses lossy display text. A replacement character could name a different folder.
        let initial_cwd = ids
            .initial_cwd
            .to_str()
            .filter(|path| absolute(path) && !path.contains('\u{fffd}'))
            .map(str::to_owned);
        let draft = Draft {
            directory: initial_cwd.clone().unwrap_or_default(),
            ..Draft::default()
        };
        Ok(Self(Rc::new(RefCell::new(State {
            initial_cwd,
            wizard_id: NEXT_WIZARD.fetch_add(1, Ordering::Relaxed),
            existing: draft.clone(),
            create: draft,
            ..State::default()
        }))))
    }

    pub fn view(&self) -> View {
        let state = self.0.borrow();
        View {
            mode: state.mode,
            draft: state.draft().clone(),
            phase: state.phase(),
            status: state.status.clone(),
            creating: matches!(
                state.pending,
                Some(Pending::Agent {
                    operation: AgentOperation::Create { .. },
                    ..
                })
            ),
            project: state.project.clone(),
            providers: state.providers.clone(),
        }
    }

    pub fn act(&self, action: Action, host: &mut Host<'_>) {
        let mut state = self.0.borrow_mut();
        let phase = state.phase();
        let result = match action {
            Action::Skip if phase != Phase::Closed => state.finish(None, host),
            Action::Finish if state.project.is_some() && phase != Phase::Closed => {
                state.finish(None, host)
            },
            Action::Select(mode) if matches!(phase, Phase::Editing | Phase::Browsing) => {
                let result = state.cancel_directory_work(host);
                if state.mode != mode && state.status_is_validation {
                    state.status.clear();
                }
                state.mode = mode;
                result
            },
            Action::CancelDirectoryWork => state.cancel_directory_work(host),
            Action::Edit(draft) if phase == Phase::Editing => {
                *state.draft_mut() = draft;
                Ok(())
            },
            Action::Browse if phase == Phase::Editing => state.browse(&self.0, host),
            Action::Submit if phase == Phase::Editing => state.submit(&self.0, host),
            Action::OpenTerminal if phase == Phase::LaunchChoice => {
                state.prepare(AfterMount::Terminal, &self.0, host)
            },
            Action::LaunchAgent(provider) if phase == Phase::LaunchChoice => {
                state.launch_agent(provider, host)
            },
            _ => return,
        };
        state.present(result, host);
    }

    pub fn update(&self, event: Event, host: &mut Host<'_>) {
        let mut state = self.0.borrow_mut();
        if state.closed {
            return;
        }
        let result = match event {
            Event::BeforeClose => state.dismiss(host),
            Event::HostFolderChanged(path)
                if state.mount_actor.as_ref() == Some(host.actor()) && path == Path::new("/") =>
            {
                state.mount_actor = None;
                state.host_ready = true;
                if matches!(state.pending, Some(Pending::Mount(_)))
                    && let Some(Pending::Mount(action)) = state.pending.take()
                {
                    state.after_mount(action, &self.0, host)
                } else {
                    return;
                }
            },
            Event::FailedToChangeHostFolder(reason)
                if state.mount_actor.as_ref() == Some(host.actor()) =>
            {
                state.mount_actor = None;
                if matches!(state.pending, Some(Pending::Mount(_))) {
                    state.pending = None;
                    Err(anyhow!(
                        "Could not prepare local folders: {}",
                        reason.as_deref().unwrap_or("try again")
                    ))
                } else {
                    return;
                }
            },
            Event::CustomMessage(topic, payload) if topic == "agent-response" => {
                let Some(result) = state.agent_response(&payload, host) else {
                    return;
                };
                result
            },
            _ => return,
        };
        state.present(result, host);
    }

    #[cfg(test)]
    pub(crate) fn next_request(&self) -> String {
        let state = self.0.borrow();
        format!("project-wizard:{}:{}", state.wizard_id, state.request + 1)
    }

    pub fn unload(&self, host: &mut Host<'_>) {
        self.0.borrow_mut().dismiss(host).non_fatal();
    }
}

enum AfterMount {
    Probe(String),
    Terminal,
}

enum Pending {
    Mount(AfterMount),
    Pick(TaskId),
    Probe(TaskId),
    Agent {
        id: String,
        actor: Actor,
        operation: AgentOperation,
    },
}

enum AgentOperation {
    Create { name: String, destination: String },
    Spawn,
}

#[derive(Default)]
pub(crate) struct State {
    initial_cwd: Option<String>,
    wizard_id: u64,
    request: u64,
    mode: Mode,
    existing: Draft,
    create: Draft,
    status: String,
    /// `status` is about the current mode's draft, so it ends with a switch to the other mode.
    status_is_validation: bool,
    mount_actor: Option<Actor>,
    host_ready: bool,
    agent_subscribed: bool,
    pending: Option<Pending>,
    project: Option<CreatedProject>,
    providers: Vec<String>,
    unconfirmed: bool,
    closed: bool,
}

impl State {
    fn phase(&self) -> Phase {
        if self.closed {
            Phase::Closed
        } else if matches!(self.pending, Some(Pending::Pick(_))) {
            Phase::Browsing
        } else if self.pending.is_some() {
            Phase::Pending
        } else if self.unconfirmed {
            Phase::LaunchUnconfirmed
        } else if self.project.is_some() {
            Phase::LaunchChoice
        } else {
            Phase::Editing
        }
    }

    fn draft(&self) -> &Draft {
        match self.mode {
            Mode::Existing => &self.existing,
            Mode::Create => &self.create,
        }
    }

    fn draft_mut(&mut self) -> &mut Draft {
        match self.mode {
            Mode::Existing => &mut self.existing,
            Mode::Create => &mut self.create,
        }
    }

    fn present(&mut self, result: Result<()>, host: &mut Host<'_>) {
        if let Err(error) = result {
            self.status = format!("{error:#}");
            self.status_is_validation = error.downcast_ref::<CheckFirst>().is_none();
        }
        host.request_render();
    }

    fn refuse(&mut self, message: String) {
        self.status = message;
        self.status_is_validation = true;
    }

    fn directory(&self, host: &mut Host<'_>) -> Result<String> {
        let text = &self.draft().directory;
        if text.contains('\0') {
            return Err(anyhow!("The folder path contains a NUL character."));
        }
        if let Some(tail) = text
            .strip_prefix("~/")
            .or_else(|| (text == "~").then_some(""))
        {
            let env = host
                .call(
                    Command::GetSessionEnvironmentVariables,
                    |reply| match reply {
                        TypedReply::StringMap(env) => Some(env),
                        _ => None,
                    },
                )
                .context("Cannot expand HOME. Enter an absolute folder path")?;
            let home = env
                .get("HOME")
                .filter(|path| absolute(path))
                .context("HOME is unavailable or invalid. Enter an absolute folder path")?;
            return Ok(if tail.is_empty() {
                home.clone()
            } else {
                join(home, tail.trim_start_matches('/'))
            });
        }
        if absolute(text) {
            return Ok(text.clone());
        }
        let base = self.initial_cwd.as_deref().context(
            "The starting folder could not be read reliably. Enter an absolute folder path",
        )?;
        Ok(if text.is_empty() {
            base.to_owned()
        } else {
            join(base, text)
        })
    }

    fn browse(&mut self, state: &Rc<RefCell<Self>>, host: &mut Host<'_>) -> Result<()> {
        let root = self.directory(host)?;
        let state = Rc::downgrade(state);
        let id = host
            .pick(
                PickOptions {
                    kind: PickKind::Directory,
                    roots: Some(vec![root]),
                    extensions: None,
                    hidden: None,
                    timeout_ms: None,
                },
                move |host, result| {
                    if let Some(state) = state.upgrade() {
                        let mut state = state.borrow_mut();
                        state.pending = None;
                        state.status.clear();
                        match result {
                            Ok(Some(path)) if absolute(&path) => state.draft_mut().directory = path,
                            Ok(Some(_)) => state.refuse(
                                "The picker did not return an absolute folder path.".into(),
                            ),
                            Ok(None) => {},
                            Err(error) => state.refuse(error),
                        }
                        host.request_render();
                    }
                    Ok(())
                },
            )
            .context("Could not browse for a folder")?;
        self.pending = Some(Pending::Pick(id));
        self.status.clear();
        Ok(())
    }

    fn cancel_directory_work(&mut self, host: &mut Host<'_>) -> Result<()> {
        match self.pending {
            Some(Pending::Pick(id) | Pending::Probe(id)) => {
                self.pending = None;
                self.status.clear();
                host.cancel(id)
                    .context("Could not cancel folder selection")?;
            },
            Some(Pending::Mount(_)) => {
                self.pending = None;
                self.status.clear();
            },
            _ => {},
        }
        Ok(())
    }

    fn submit(&mut self, state: &Rc<RefCell<Self>>, host: &mut Host<'_>) -> Result<()> {
        let draft = self.draft();
        if draft.directory.trim().is_empty() {
            return Err(anyhow!("Enter a folder path or browse for a folder."));
        }
        if self.mode == Mode::Create
            && (draft.folder.trim().is_empty()
                || draft.folder.contains(['/', '\0'])
                || matches!(draft.folder.as_str(), "." | ".."))
        {
            return Err(anyhow!(
                "Enter a new folder name as a single path component."
            ));
        }
        self.prepare(AfterMount::Probe(self.directory(host)?), state, host)
    }

    fn prepare(
        &mut self,
        action: AfterMount,
        state: &Rc<RefCell<Self>>,
        host: &mut Host<'_>,
    ) -> Result<()> {
        if self.host_ready {
            return self.after_mount(action, state, host);
        }
        if let Some(actor) = &self.mount_actor {
            if actor != host.actor() {
                return Err(anyhow!(
                    "Local folders are still being prepared for the previous request."
                ));
            }
        } else {
            host.command(Command::ChangeHostFolder("/".into()))
                .context("Could not prepare local folders")?;
            self.mount_actor = Some(host.actor().clone());
        }
        self.pending = Some(Pending::Mount(action));
        self.status = "Preparing local folders…".into();
        Ok(())
    }

    fn after_mount(
        &mut self,
        action: AfterMount,
        state: &Rc<RefCell<Self>>,
        host: &mut Host<'_>,
    ) -> Result<()> {
        let AfterMount::Probe(path) = action else {
            return self.open_terminal(host);
        };
        let state = Rc::downgrade(state);
        let id = host
            .run_command(probe(path), move |host, result| {
                if let Some(state) = state.upgrade() {
                    let mut state = state.borrow_mut();
                    state.pending = None;
                    let result = probe_root(&result)
                        .and_then(|(root, parent)| state.register(root, parent, host));
                    state.present(result, host);
                }
                Ok(())
            })
            .context("Could not start checking the folder")?;
        self.pending = Some(Pending::Probe(id));
        self.status = "Checking project folder…".into();
        Ok(())
    }

    fn register(
        &mut self,
        root: &str,
        identity: DirectoryIdentity,
        host: &mut Host<'_>,
    ) -> Result<()> {
        let draft = self.draft();
        if self.mode == Mode::Create {
            let destination = join(root, &draft.folder);
            let name = if draft.name.trim().is_empty() {
                &draft.folder
            } else {
                &draft.name
            };
            let name = project(name, &destination)?.name;
            self.subscribe_agent(host)?;
            define_projects(host)?;
            self.dispatch_agent(
                AgentRequest::CreateProject {
                    name: name.clone(),
                    destination: destination.clone().into(),
                    parent: Some(identity),
                },
                AgentOperation::Create {
                    name,
                    destination: destination.clone(),
                },
                host,
            )
            .map_err(|error| {
                if pre_dispatch(&error, "AgentControl") {
                    anyhow!(error)
                } else {
                    anyhow!(CheckFirst(format!(
                        "{error}. Check {destination} and `yinz action project-list` before submitting again."
                    )))
                }
            })?;
            self.status = format!(
                "Creating project… It may still finish after Skip. Look in {destination} and in `yinz action project-list`."
            );
        } else {
            let saved = remember(root, draft.name.trim(), host)?;
            self.saved(saved, host)?;
        }
        Ok(())
    }

    fn saved(&mut self, project: CreatedProject, host: &mut Host<'_>) -> Result<()> {
        self.project = Some(project);
        self.status.clear();
        let providers = host
            .call(Command::GetAgentProviders, |reply| match reply {
                TypedReply::AgentProviders(providers) => Some(providers),
                _ => None,
            })
            .context("Could not load agent choices. You can open a terminal or finish setup")?;
        self.providers = with_snapshot(&providers, offered);
        Ok(())
    }

    fn launch_agent(&mut self, provider: String, host: &mut Host<'_>) -> Result<()> {
        if !self.providers.contains(&provider) {
            return Err(anyhow!("Choose an available agent provider."));
        }
        let saved = self
            .project
            .as_ref()
            .context("Save a project before launching")?;
        let request = AgentRequest::Spawn {
            placement: Default::default(),
            spec: AgentSpawnSpec {
                kind: Some(provider),
                allow_outside_worktree: Some(true),
                ..Default::default()
            },
            cwd: Some(saved.root.clone()),
            project: Some(saved.name.clone()),
            remote_host: None,
        };
        self.subscribe_agent(host)?;
        match self.dispatch_agent(request, AgentOperation::Spawn, host) {
            Ok(()) => self.status = "Launching agent…".into(),
            Err(error) if pre_dispatch(&error, "AgentControl") => {
                return Err(error).context("Could not launch the agent")
            },
            Err(error) => self.launch_unconfirmed(&error.to_string()),
        }
        Ok(())
    }

    fn subscribe_agent(&mut self, host: &mut Host<'_>) -> Result<()> {
        if !self.agent_subscribed {
            host.command(Command::Subscribe([EventType::CustomMessage].into()))
                .context("Could not subscribe to agent operation results")?;
            self.agent_subscribed = true;
        }
        Ok(())
    }

    fn dispatch_agent(
        &mut self,
        request: AgentRequest,
        operation: AgentOperation,
        host: &mut Host<'_>,
    ) -> std::result::Result<(), Error> {
        self.request += 1;
        let id = format!("project-wizard:{}:{}", self.wizard_id, self.request);
        let request =
            serde_json::to_string(&request).map_err(|error| Error::Local(error.to_string()))?;
        host.command(Command::AgentControl {
            id: id.clone(),
            request,
        })?;
        self.pending = Some(Pending::Agent {
            id,
            actor: host.actor().clone(),
            operation,
        });
        Ok(())
    }

    fn agent_response(&mut self, payload: &str, host: &mut Host<'_>) -> Option<Result<()>> {
        let Some(Pending::Agent { id, actor, .. }) = &self.pending else {
            return None;
        };
        if actor != host.actor() {
            return None;
        }
        let envelope: Value = serde_json::from_str(payload).ok()?;
        if envelope["id"].as_str() != Some(id) {
            return None;
        }
        let Some(Pending::Agent { operation, .. }) = self.pending.take() else {
            return None;
        };
        let response = &envelope["response"];
        let outcome = serde_json::from_value::<AgentOutcome>(response["outcome"].clone()).ok();
        let message = response["message"].as_str();
        Some(match operation {
            AgentOperation::Create { name, destination } => {
                if outcome != Some(AgentOutcome::Ok) {
                    return Some(Err(anyhow!(CheckFirst(
                        message
                            .unwrap_or("Could not confirm project creation.")
                            .to_owned()
                    ))));
                }
                serde_json::from_value::<CreatedProject>(response["project"].clone())
                    .map_err(|error| {
                        anyhow!(CheckFirst(format!(
                            "Could not confirm the created project: {error}"
                        )))
                    })
                    .and_then(|saved| {
                        if saved.name != name
                            || saved.root.as_os_str() != Path::new(&destination).as_os_str()
                        {
                            self.status_is_validation = false;
                            self.status = format!(
                                "The host created and registered project {:?} at {:?}. \
                                 This differs from your request. Check the project registry before submitting again.",
                                saved.name, saved.root
                            );
                            return Ok(());
                        }
                        self.saved(saved, host)
                    })
            },
            AgentOperation::Spawn => {
                if outcome == Some(AgentOutcome::Ok)
                    && let Some(pane) = terminal_id(&response["spawned"]["pane_id"])
                {
                    self.finish(Some(pane), host)
                } else if confirmed_rejection(outcome, response) {
                    Err(anyhow!(
                        "{}",
                        message.unwrap_or("The host rejected the agent launch.")
                    ))
                } else {
                    self.launch_unconfirmed(
                        message.unwrap_or("Could not confirm the agent launch."),
                    );
                    Ok(())
                }
            },
        })
    }

    fn open_terminal(&mut self, host: &mut Host<'_>) -> Result<()> {
        let root = self
            .project
            .as_ref()
            .and_then(|project| project.root.to_str())
            .context("Save a project before launching")?;
        match host.command(Command::OpenTerminalNearPlugin(FileToOpen::new(host_path(
            root,
        )))) {
            Ok(TypedReply::Launch(LaunchReply::NullableTerminal(Some(pane)))) => {
                self.finish(Some(pane), host)
            },
            // The host reports an error only when no terminal was launched.
            Err(error @ (Error::Host(_) | Error::Local(_) | Error::GrantExhausted)) => {
                Err(error.into_user()).context("Could not open a terminal")
            },
            result => {
                let error = result.err().map(|error| error.to_string());
                self.launch_unconfirmed(
                    error
                        .as_deref()
                        .unwrap_or("Could not confirm that the terminal opened."),
                );
                Ok(())
            },
        }
    }

    fn launch_unconfirmed(&mut self, diagnostic: &str) {
        self.unconfirmed = true;
        self.status = format!(
            "{diagnostic} Check existing panes before launching again. Your project is saved."
        );
    }

    fn dismiss(&mut self, host: &mut Host<'_>) -> Result<()> {
        self.closed = true;
        self.mount_actor = None;
        let result = self.cancel_directory_work(host);
        self.pending = None;
        result
    }

    fn finish(&mut self, pane: Option<TerminalId>, host: &mut Host<'_>) -> Result<()> {
        self.dismiss(host).non_fatal();
        host.command(Command::CloseSelf)
            .context("Could not close project setup")?;
        if let Some(pane) = pane {
            host.command(Command::FocusTerminalPane(pane, false, false))
                .context("Could not focus the launched pane")?;
        }
        Ok(())
    }
}

fn absolute(path: &str) -> bool {
    path.starts_with('/') && !path.contains('\0')
}

/// Text telling the user to look for a possible result before trying again, unlike a message
/// about the draft.
#[derive(Debug)]
struct CheckFirst(String);

impl std::fmt::Display for CheckFirst {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for CheckFirst {}

/// Print the physical folder, then its device and inode on a line of their own. GNU and
/// BusyBox `stat` take `-c`; BSD and macOS take `-f`.
const PROBE: &str = r#"CDPATH= cd -P -- "$1" && pwd -P && {
stat -c '%d %i' . 2>/dev/null || stat -f '%d %i' .
}"#;

pub(crate) fn probe(path: String) -> Command {
    Command::RunCommand(
        vec![
            "/bin/sh".into(),
            "-c".into(),
            PROBE.into(),
            "yinz-project".into(),
            path,
        ],
        Default::default(),
        "/host".into(),
        Default::default(),
        None,
        None,
    )
}

fn probe_root(result: &CommandResult) -> Result<(&str, DirectoryIdentity)> {
    if result.exit_code != Some(0) {
        return Err(anyhow!(
            "Could not open that folder. Check that it exists and is readable."
        ));
    }
    let output = std::str::from_utf8(&result.stdout).context("The folder path is not UTF-8")?;
    // The folder's own name can contain line breaks, so the last line is the identity.
    let (root, identity) = output
        .strip_suffix('\n')
        .and_then(|output| output.rsplit_once('\n'))
        .context("Incomplete folder path from the host")?;
    let identity = directory_identity(identity).context("Could not identify that folder")?;
    if !absolute(root) || project_data::paths::normalize(root).as_deref() != Ok(root) {
        return Err(anyhow!("Could not resolve an absolute project folder."));
    }
    Ok((root, identity))
}

fn directory_identity(line: &str) -> Option<DirectoryIdentity> {
    let number = |text: &str| {
        text.bytes()
            .all(|byte| byte.is_ascii_digit())
            .then(|| text.parse().ok())
            .flatten()
    };
    let (device, inode) = line.split_once(' ')?;
    Some(DirectoryIdentity {
        device: number(device)?,
        inode: number(inode)?,
    })
}

fn project(name: &str, root: &str) -> Result<projects::Project> {
    if !absolute(root) {
        return Err(anyhow!(
            "The project root must be an absolute path without NUL."
        ));
    }
    projects::validate(name, root).map_err(|error| anyhow!(error))
}

fn define_projects(host: &mut Host<'_>) -> Result<()> {
    host.command(Command::DataDefineEntity {
        namespace: Some(store::SHARED.into()),
        def: store::project_def(),
        allow_destructive: false,
    })
    .context("Could not initialize the project registry")?;
    Ok(())
}

const INCOMPLETE_REGISTRY: &str =
    "The project list is incomplete. Enter a project name to look it up directly.";

fn remember(root: &str, entered: &str, host: &mut Host<'_>) -> Result<CreatedProject> {
    define_projects(host)?;
    let infer_name = entered.is_empty();
    let name = if infer_name {
        leaf(root).map(str::trim).unwrap_or("root")
    } else {
        entered
    };
    let request = store::project_list_request().in_namespace(store::SHARED);
    let mut request = if infer_name {
        // Any stored root can be a symlink to this folder.
        request.select(["id", "rev", "name", "root"])
    } else {
        request.filter(Pred::eq("name", name).or(Pred::eq("root", root)))
    };
    let mut fetch = |request| {
        host.call(Command::DataFetch { request }, |reply| match reply {
            TypedReply::DataFetch(rows) => Some(rows),
            _ => None,
        })
        .context("Could not read the project registry")
    };
    let mut rows = fetch(request.clone())?;
    let paged = infer_name && rows.truncated;
    while infer_name && rows.truncated {
        let cursor = rows
            .next_cursor
            .filter(|&cursor| request.after_id.is_none_or(|previous| cursor > previous))
            .context(INCOMPLETE_REGISTRY)?;
        request = request.after_id(cursor);
        let page = fetch(request.clone())?;
        if page.columns != rows.columns {
            return Err(anyhow!(
                "The project registry returned inconsistent columns."
            ));
        }
        rows.rows.extend(page.rows);
        rows.truncated = page.truncated;
        rows.next_cursor = page.next_cursor;
    }
    let mut mutations = if infer_name {
        vec![Mutation::AssertRows {
            entity: "project".into(),
            filter: Pred::not_null("root"),
            rows: registry_revisions(&rows)?,
        }]
    } else {
        vec![
            projects::assert_projects(&rows, "name", &[name]).map_err(|error| anyhow!(error))?,
            projects::assert_projects(&rows, "root", &[root]).map_err(|error| anyhow!(error))?,
        ]
    };
    if let Some(result) = reuse_project(&rows, infer_name, name, root) {
        // Check all pages before using their result, including a duplicate name from a replaced row.
        if paged {
            let report = apply_projects(host, mutations).map_err(|error| match error {
                Error::Host(message) if message.starts_with("data conflict: ") => {
                    anyhow!("The project registry changed. Submit again to recheck it.")
                },
                error => anyhow!(error).context("Could not verify the project registry"),
            })?;
            if report.rows_written != 0
                || report.rows_deleted != 0
                || !report.ids.is_empty()
                || report.per_mutation != [0]
            {
                return Err(anyhow!("The host did not confirm the project registry."));
            }
        }
        return result;
    }
    let project = project(name, root)?;
    let mut put = projects::to_mutation(&project);
    if let Mutation::Put { expect_rev, .. } = &mut put {
        *expect_rev = Some(REV_ABSENT);
    } else {
        return Err(anyhow!(
            "Could not build an insert-only project registration."
        ));
    }
    mutations.push(put);
    let report = apply_projects(host, mutations).map_err(|error| match error {
        Error::Reply(_) | Error::Wire(_) => anyhow!(CheckFirst(format!(
            "Could not confirm that the project was saved: {error}. Check the project registry."
        ))),
        error => anyhow!(error).context("Could not save the project"),
    })?;
    if report.rows_written != 1 || report.rows_deleted != 0 || report.ids.len() != 1 {
        return Err(anyhow!(CheckFirst(
            "The host did not confirm the project registration. Check the project registry.".into()
        )));
    }
    Ok(CreatedProject {
        name: project.name,
        root: project.root.into(),
    })
}

fn reuse_project(
    rows: &DataRows,
    infer_name: bool,
    name: &str,
    root: &str,
) -> Option<Result<CreatedProject>> {
    let matching = projects::from_rows(rows);
    if matching.len() != rows.len()
        || matching.values().any(|saved| {
            (!infer_name && saved.name != name && saved.root != root)
                || !project(&saved.name, &saved.root)
                    .is_ok_and(|valid| valid.name == saved.name && valid.root == saved.root)
        })
    {
        return Some(Err(anyhow!(
            "The project registry returned invalid matching rows."
        )));
    }
    let same_folder = |saved: &projects::Project| {
        saved.root == root
            || Path::new(&saved.root)
                .canonicalize()
                .is_ok_and(|resolved| resolved == Path::new(root))
    };
    let candidate = if infer_name {
        matching.values().find(|saved| same_folder(saved))
    } else {
        matching.get(name).filter(|saved| same_folder(saved))
    };
    if let Some(saved) = candidate {
        return Some(Ok(CreatedProject {
            name: saved.name.clone(),
            root: root.into(),
        }));
    }
    matching.get(name).map(|saved| {
        Err(anyhow!(
            "The name is already registered at {}. Enter another name or use the stored project.",
            saved.root
        ))
    })
}

fn apply_projects(
    host: &mut Host<'_>,
    mutations: Vec<Mutation>,
) -> std::result::Result<ApplyReport, Error> {
    host.call(
        Command::DataApply {
            namespace: Some(store::SHARED.into()),
            mutations,
        },
        |reply| match reply {
            TypedReply::DataApply(report) => Some(report),
            _ => None,
        },
    )
}

fn registry_revisions(rows: &DataRows) -> Result<Vec<(DataRowId, DataRevision)>> {
    if rows.truncated || rows.next_cursor.is_some() {
        return Err(anyhow!(INCOMPLETE_REGISTRY));
    }
    rows.rows
        .iter()
        .map(|row| match (rows.get(row, "id"), rows.get(row, "rev")) {
            (Some(DataValue::Int(id)), Some(DataValue::Int(rev))) if *id > 0 && *rev > 0 => {
                Ok((DataRowId::new(*id), DataRevision::new(*rev)))
            },
            _ => Err(anyhow!(
                "Project rows are missing revisions. Reload and retry."
            )),
        })
        .collect()
}

pub(crate) fn pre_dispatch(error: &Error, command: &str) -> bool {
    // Permission errors from the SDK command dispatcher identify the rejected command.
    matches!(error, Error::Local(_) | Error::GrantExhausted)
        || matches!(error, Error::Host(message) if message.starts_with(&format!("'{command}' requires '")))
}

fn terminal_id(value: &Value) -> Option<TerminalId> {
    let raw = value.as_str()?;
    let pane = raw.parse::<PaneId>().ok()?;
    match pane {
        PaneId::Terminal(id) if pane.to_string() == raw => Some(id),
        _ => None,
    }
}

fn confirmed_rejection(outcome: Option<AgentOutcome>, response: &Value) -> bool {
    if !response["spawned"].is_null() {
        return false;
    }
    if response["launch"].is_null() {
        return outcome == Some(AgentOutcome::Rejected);
    }
    matches!(outcome, Some(AgentOutcome::Rejected | AgentOutcome::Failed))
        && serde_json::from_value::<LaunchReceipt>(response["launch"].clone()).is_ok_and(
            |receipt| {
                matches!(
                    receipt.outcome,
                    LaunchOutcome::Rejected | LaunchOutcome::Failed | LaunchOutcome::Cancelled
                ) && matches!(
                    receipt.process,
                    ProcessState::NotStarted | ProcessState::Exited
                ) && !receipt.resources.cleanup_pending
                    && receipt.spawned.is_none()
            },
        )
}

#[cfg(test)]
#[path = "unit/project_wizard.rs"]
mod tests;
