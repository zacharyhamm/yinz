//! The headless service behind `yinz action project-list`, `project-remember`, `project-rename`,
//! `project-merge` and `project-forget`, the archive queries of `yinz agent`, and the project
//! names on panes and tabs.
//!
//! It makes projects from the checkouts in the agent service's snapshots. Those snapshots cause
//! shared writes, so they count only when they come from the session's one agent service.

use crate::{
    Discovered, EntryPage, Filter, Import, Project, ProjectStore, Registry, Timeline, WriteError,
    CONFLICT_PREFIX,
};
use agent_proto::{
    agents::{self, AgentPane},
    run_history,
    service_api::{self, ReplySequence, SERVICE_LOCATION},
    wire::{PollReply, AGENT_HELLO, AGENT_SNAPSHOT},
};
use project_data::projects::{self, Repository};
use serde_json::{json, Map, Value};
use std::{
    collections::BTreeMap,
    time::{SystemTime, UNIX_EPOCH},
};
use yinz_plugin_sdk::{
    types::{
        agent::provider::{self, AgentProvider},
        data::{EventType, PipeSource},
        internal_ids::{DataWatchId, HostId, PluginId, SessionName, TabId, TerminalId},
        pane_id::PaneId,
        plugin_data::DataRows,
        units::FractionalSeconds,
    },
    Capabilities, Error, Event, Host, PipeMessage, Plugin, PluginCommand, TypedReply,
};

const RETRY_SECONDS: f64 = 5.0;
const QUERY: &str = "store_query";
const MUTATE: &str = "store_mutate";

/// What `SetProjectContext` last told the session: every project's name, the project of each
/// terminal pane, and each project's remote or folder.
type Context = (Vec<String>, Vec<(PaneId, String)>, BTreeMap<String, String>);

pub struct ProjectStorePlugin {
    /// Wall-clock milliseconds, for the ages in archive replies.
    clock: Box<dyn Fn() -> i64>,
    host_id: HostId,
    providers: Vec<AgentProvider>,
    watch: Option<DataWatchId>,
    service: ReplySequence,
    /// The newest snapshot that listed panes.
    latest: Option<PollReply>,
    /// Discovery or publication is due. The timer tries again until it succeeds.
    stale: bool,
    published_context: Option<Context>,
    published_tabs: Option<BTreeMap<TabId, String>>,
}

impl Default for ProjectStorePlugin {
    fn default() -> Self {
        Self::with_clock(|| {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |elapsed| elapsed.as_millis() as i64)
        })
    }
}

impl Plugin for ProjectStorePlugin {
    const CAPABILITIES: Capabilities = Capabilities {
        pipe: true,
        ..Capabilities::NONE
    };

    /// A step that fails is logged and the rest still run: CLI callers wait for an answer
    /// whether or not the import or the watch worked.
    fn load(&mut self, _: BTreeMap<String, String>, host: &mut Host<'_>) {
        let subscribed = subscribe(EventType::AgentProvidersChanged, host);
        logged("subscribing to agent providers", subscribed, host);
        self.providers = host
            .call(PluginCommand::GetAgentProviders, |reply| match reply {
                TypedReply::AgentProviders(providers) => Some(providers),
                _ => None,
            })
            .unwrap_or_default();
        let ids = host.get_plugin_ids();
        if let Some(ids) = logged("reading the host identity", ids, host) {
            self.host_id = ids.host_id;
        }
        let defined = ProjectStore::new(host, &self.host_id).define();
        logged("declaring shared data", defined, host);
        let armed = subscribe(EventType::Timer, host).and_then(|()| arm_timer(host));
        logged("starting the retry timer", armed, host);
        let imported = ProjectStore::new(host, &self.host_id).import_legacy();
        if let Some(Import::Imported { projects: 1.. }) =
            logged("importing legacy projects", imported, host)
        {
            host.log("project-store: imported legacy projects");
        }
        let watched = ProjectStore::new(host, &self.host_id).watch();
        if let Some(handle) = logged("could not watch projects", watched, host) {
            self.watch = Some(handle.watch_id);
            self.publish_rows(&handle.rows, host);
        }
        subscribe_to_agents(host);
    }

    fn update(&mut self, event: Event, host: &mut Host<'_>) -> bool {
        match event {
            Event::AgentProvidersChanged(providers) => {
                self.providers = providers;
                // Another provider can turn a pane of the current snapshot into an agent.
                self.stale |= self.latest.is_some();
                self.refresh(host);
            },
            Event::Timer(_) => {
                self.refresh(host);
                let armed = arm_timer(host);
                logged("restarting the retry timer", armed, host);
            },
            Event::PluginDataChanged { watch_id, rows, .. } if Some(watch_id) == self.watch => {
                let due = self.stale;
                self.refresh(host);
                // A refresh reads rows at least as new as these.
                if !due || self.stale {
                    self.publish_rows(&rows, host);
                }
            },
            _ => {},
        }
        false
    }

    fn pipe(&mut self, message: PipeMessage, host: &mut Host<'_>) -> bool {
        match message.name.as_str() {
            AGENT_HELLO => {
                self.service
                    .accept_store_hello(&message, || agent_service(host));
                subscribe_to_agents(host);
            },
            AGENT_SNAPSHOT => {
                let reply = self
                    .service
                    .accept_snapshot(&message, || agent_service(host));
                if let Some(reply) = reply.filter(|reply| reply.panes.is_some()) {
                    self.latest = Some(reply);
                    self.stale = true;
                    self.refresh(host);
                }
            },
            QUERY | MUTATE => self.request(message, host),
            _ => {},
        }
        false
    }
}

// ---------------------------------------------------------------------------
// Discovery and publication
// ---------------------------------------------------------------------------

impl ProjectStorePlugin {
    pub fn with_clock(clock: impl Fn() -> i64 + 'static) -> Self {
        Self {
            clock: Box::new(clock),
            host_id: HostId::default(),
            providers: Vec::new(),
            watch: None,
            service: ReplySequence::default(),
            latest: None,
            stale: false,
            published_context: None,
            published_tabs: None,
        }
    }

    /// If it is due, discover projects from the latest snapshot and publish the result.
    fn refresh(&mut self, host: &mut Host<'_>) {
        if !self.stale {
            return;
        }
        let store = ProjectStore::new(host, &self.host_id);
        let found = match &self.latest {
            Some(latest) => store.discover(&self.agent_checkouts(latest)),
            None => store
                .list()
                .map_err(WriteError::Failed)
                .map(|registry| Discovered {
                    registry,
                    unsaved: None,
                }),
        };
        match found {
            Ok(found) => {
                if let Some(reason) = found.unsaved {
                    // The names are still right, so show them. The next snapshot saves again.
                    host.log(&format!(
                        "project-store: could not save discovered projects: {reason}"
                    ));
                }
                self.stale = !self.publish(&found.registry, host);
            },
            Err(error) => host.log(&format!(
                "project-store: could not refresh projects, will retry: {error}"
            )),
        }
    }

    /// Local checkouts that an agent works in. A shell alone makes no project.
    fn agent_checkouts(&self, latest: &PollReply) -> Vec<Repository> {
        provider::with_snapshot(&self.providers, || {
            latest
                .panes
                .iter()
                .flatten()
                .filter(|pane| agents::classify(pane, &latest.manual_kinds).is_some())
                .filter_map(|pane| latest.repositories.get(&pane.checkout_location()?))
                .filter(|repository| repository.host.is_none())
                .cloned()
                .collect()
        })
    }

    /// Publish a watch result. It stops at one page, so read a larger registry in full rather
    /// than drop the names of the projects beyond it.
    fn publish_rows(&mut self, rows: &DataRows, host: &mut Host<'_>) {
        let registry = match rows.truncated {
            false => projects::from_rows(rows),
            true => {
                let listed = ProjectStore::new(host, &self.host_id).list();
                let Some(registry) = logged("reading all projects", listed, host) else {
                    self.stale = true;
                    return;
                };
                registry
            },
        };
        self.stale |= !self.publish(&registry, host);
    }

    /// Returns whether the session has everything. A refused part is sent again on retry.
    fn publish(&mut self, registry: &Registry, host: &mut Host<'_>) -> bool {
        let context = context(registry, self.latest.as_ref());
        if self.published_context.as_ref() != Some(&context) {
            let (names, panes, sources) = context.clone();
            let sent = host.command(PluginCommand::SetProjectContext(names, panes, sources));
            if logged("publishing projects", sent, host).is_none() {
                return false;
            }
            self.published_context = Some(context);
        }
        let Some(latest) = &self.latest else {
            return true;
        };
        let tabs = tab_names(registry, latest);
        if self.published_tabs.as_ref() != Some(&tabs) {
            let sent = host.command(PluginCommand::SetTabProjects(tabs.clone()));
            if logged("publishing tab names", sent, host).is_none() {
                return false;
            }
            self.published_tabs = Some(tabs);
        }
        true
    }
}

fn all_panes(reply: &PollReply) -> impl Iterator<Item = &AgentPane> {
    reply.panes.iter().flatten().chain(&reply.suppressed_panes)
}

fn context(registry: &Registry, latest: Option<&PollReply>) -> Context {
    let mut panes: Vec<_> = latest
        .into_iter()
        .flat_map(|reply| all_panes(reply).map(|pane| (pane, &reply.repositories)))
        .filter_map(|(pane, probed)| {
            let project =
                projects::registered_for_cwd(probed, registry, &pane.checkout_location()?)?;
            Some((pane.pane_id, project.name.clone()))
        })
        .collect();
    panes.sort();
    let panes = panes
        .into_iter()
        .map(|(id, name)| (PaneId::Terminal(TerminalId::new(id)), name))
        .collect();
    let sources = registry
        .values()
        .map(|project| {
            let remote = project
                .remote
                .as_ref()
                .filter(|remote| !remote.trim().is_empty());
            (
                project.name.clone(),
                remote.unwrap_or(&project.root).clone(),
            )
        })
        .collect();
    (registry.keys().cloned().collect(), panes, sources)
}

fn tab_names(registry: &Registry, latest: &PollReply) -> BTreeMap<TabId, String> {
    let owners = all_panes(latest)
        .filter_map(|pane| {
            let location = pane.checkout_location()?;
            let label = projects::label_for_cwd(&latest.repositories, registry, &location)?;
            let branch = latest
                .repositories
                .get(&location)
                .and_then(|repository| repository.branch.clone());
            Some((pane.pane_id, (label, branch)))
        })
        .collect();
    agents::tab_project_labels(all_panes(latest), &owners)
        .into_iter()
        .filter_map(|(tab, projects)| Some((tab, agents::tab_project_label(&projects)?)))
        .collect()
}

// ---------------------------------------------------------------------------
// Requests
// ---------------------------------------------------------------------------

/// Fields of an operation's `args`. Blank text counts as absent, as does a value of another type.
struct Args(Map<String, Value>);

impl Args {
    fn text(&self, key: &str) -> Option<&str> {
        self.raw_text(key)
            .map(str::trim)
            .filter(|text| !text.is_empty())
    }

    fn raw_text(&self, key: &str) -> Option<&str> {
        self.0.get(key)?.as_str()
    }

    fn number(&self, key: &str) -> Option<u64> {
        self.0.get(key)?.as_u64()
    }

    fn size(&self, key: &str) -> Option<u32> {
        self.number(key)
            .map(|number| u32::try_from(number).unwrap_or(u32::MAX))
    }
}

struct Request {
    op: String,
    args: Value,
    structured: bool,
}

impl Request {
    fn parse(payload: &str) -> Option<Self> {
        let Value::Object(mut fields) = serde_json::from_str(payload).ok()? else {
            return None;
        };
        if !fields.get("request_id").is_none_or(Value::is_string) {
            return None;
        }
        Some(Self {
            op: fields.get("op")?.as_str()?.to_owned(),
            structured: match fields.get("structured_reply") {
                None => false,
                Some(structured) => structured.as_bool()?,
            },
            args: fields.remove("args").unwrap_or_default(),
        })
    }
}

impl ProjectStorePlugin {
    /// Answer the CLI. Other plugins read shared data themselves, so their requests are ignored.
    fn request(&mut self, message: PipeMessage, host: &mut Host<'_>) {
        let caller = match message.source {
            PipeSource::Plugin(_) => return,
            // The end of the caller's input, not a request.
            PipeSource::Cli(_) if message.payload.is_none() => return,
            PipeSource::Cli(caller) => Some(caller),
            PipeSource::Keybind => None,
        };
        let request = Request::parse(message.payload.as_deref().unwrap_or_default());
        let structured = request.as_ref().is_some_and(|request| request.structured);
        let mutates = message.name == MUTATE;
        let outcome = match request {
            None if mutates => Err("could not parse mutation".into()),
            None => Err("could not parse query".into()),
            Some(Request { op, args, .. }) if mutates => self.mutate(&op, args, host),
            Some(Request { op, args, .. }) => self.query(&op, args, host),
        };
        if let Some(caller) = caller {
            reply(caller, structured, outcome, host);
        }
    }

    /// The answer is the text to show, or the edited project of a rename or merge.
    fn mutate(&self, op: &str, args: Value, host: &mut Host<'_>) -> Result<Value, String> {
        let args = Args(match args {
            Value::Object(args) => args,
            _ => Map::new(),
        });
        let store = ProjectStore::new(host, &self.host_id);
        // Every edit is planned from, and guarded by, this one read.
        let rows = store.project_rows()?;
        let required = |key| args.text(key).ok_or_else(|| format!("{key} is required"));
        let given = |key| {
            args.raw_text(key)
                .ok_or_else(|| format!("{key} is required"))
        };
        match op {
            "project_remember" => {
                let dir = args.raw_text("worktree_dir");
                let found = store
                    .remember_in(&rows, required("name")?, args.text("root"), dir)
                    .map_err(edit_error)?;
                let replacing = found
                    .replaced
                    .map(|old| format!(", replacing discovered {old}"))
                    .unwrap_or_default();
                Ok(format!("remembered {}{replacing}", found.project.name).into())
            },
            "project_forget" => {
                let project = store
                    .forget_in(&rows, required("name")?)
                    .map_err(edit_error)?;
                Ok(projects::forgotten(&project).into())
            },
            "project_rename" => changed(store.commit(projects::plan_rename(
                &rows,
                given("name")?,
                given("new_name")?,
            ))),
            "project_merge" => changed(store.commit(projects::plan_merge(
                &rows,
                given("source")?,
                given("target")?,
            ))),
            _ => Err(format!("unknown op {op}")),
        }
    }

    fn query(&self, op: &str, args: Value, host: &mut Host<'_>) -> Result<Value, String> {
        let args = Args(match args {
            Value::Null => Map::new(),
            Value::Object(args) => args,
            _ => return Err("query args must be an object".into()),
        });
        let store = ProjectStore::new(host, &self.host_id);
        let registry = store.list()?;
        if op.starts_with("agent_") {
            return archive(&store, &registry, op, &args, (self.clock)());
        }
        if op != "project_list" {
            return Err(format!("unknown op {op}"));
        }
        let listed: Vec<_> = registry
            .values()
            .map(|project| {
                json!({
                    "name": project.name,
                    "root": project.root,
                    "remote": project.remote,
                    "worktree_status": project.worktree_status,
                    "discovered": project.discovered,
                })
            })
            .collect();
        let live = self.latest.as_ref().map(|latest| {
            json!({
                "session": latest.yinz_session_name,
                "tab_projects": latest.tab_projects,
                "panes": latest.panes,
                "suppressed_panes": latest.suppressed_panes,
                "repositories": latest.repositories,
            })
        });
        Ok(json!({"projects": listed, "live": live}))
    }
}

fn edit_error(error: WriteError) -> String {
    match error {
        WriteError::Conflict(_) => {
            "the row was written by somebody else first; read it again and decide".into()
        },
        WriteError::Failed(message) => message,
    }
}

fn changed(change: Result<(String, Project), WriteError>) -> Result<Value, String> {
    match change {
        Ok((replaced, project)) => Ok(json!({"project": project, "replaced": replaced})),
        Err(WriteError::Conflict(message)) => Err(format!("{CONFLICT_PREFIX}{message}")),
        Err(WriteError::Failed(message)) => Err(message),
    }
}

fn archive(
    store: &ProjectStore<'_, '_>,
    registry: &Registry,
    op: &str,
    args: &Args,
    now: i64,
) -> Result<Value, String> {
    let project = args.text("project");
    let session = args.text("run_session");
    let host_id = args.text("host_id");
    let filter = Filter {
        yinz_session_name: session.map(SessionName::new),
        host_id: host_id.map(HostId::new),
        root: project
            .map(|name| store.project_scope(registry, name))
            .transpose()?,
        kind: args.text("kind").map(str::to_owned),
        since_ms: args.0.get("since_ms").and_then(Value::as_i64),
        active: args.0.get("active").and_then(Value::as_bool),
    };
    let limit = args.size("limit");
    let scope = || {
        let mut scope = session.map_or("all sessions".into(), |name| format!("session {name}"));
        if let Some(host) = host_id {
            scope.push_str(&format!(" · host {host}"));
        }
        if let Some(project) = project {
            scope.push_str(&format!(" · {project}"));
        }
        scope
    };
    let run_id = || args.text("run_id").ok_or("run_id is required");
    match op {
        "agent_runs" => {
            let offset = args.size("offset").unwrap_or(0);
            let page = store.runs(filter, None, offset, limit)?;
            let runs: Vec<_> = page
                .runs
                .iter()
                .map(|run| run_history::header_reply(run, registry, store.host_id, now))
                .collect();
            Ok(json!({
                "count": runs.len(),
                "runs": runs,
                "scope": scope(),
                "offset": offset,
                "more": page.next_offset.is_some(),
                "next_offset": page.next_offset,
            }))
        },
        "agent_run" => {
            let timeline = match (args.number("from_revision"), args.number("revision")) {
                (Some(from), _) => Timeline::From(from),
                (None, Some(revision)) => Timeline::Around(revision),
                (None, None) => Timeline::Newest,
            };
            let found = store.run(run_id()?, timeline, limit)?;
            let mut reply = run_history::header_reply(&found.run, registry, store.host_id, now);
            let EntryPage {
                entries,
                total,
                next_revision,
                earlier,
                ..
            } = found.page;
            reply["shown"] = entries.len().into();
            reply["entries"] = entries
                .iter()
                .map(|entry| run_history::entry_reply(entry, now))
                .collect();
            reply["entry_count"] = total.into();
            reply["earlier"] = earlier.into();
            reply["next_revision"] = next_revision.into();
            reply["more"] = next_revision.is_some().into();
            Ok(reply)
        },
        "agent_predecessors" => {
            let found = store.predecessors(run_id()?)?;
            Ok(json!({
                "anchor": found.anchor,
                "runs": found.runs,
                "diagnostic": found.diagnostic.unwrap_or_default(),
            }))
        },
        "agent_history_search" => {
            let regex = match args.0.get("regex") {
                None => false,
                Some(regex) => regex.as_bool().ok_or("regex must be a boolean")?,
            };
            let query = args.raw_text("query").ok_or("query is required")?;
            let query = if regex { query } else { query.trim() };
            let found = store.search(filter, None, args.text("run_id"), query, regex, limit)?;
            let matches: Vec<_> = found
                .hits
                .iter()
                .map(|hit| {
                    let run = found.runs.get(&hit.run_id);
                    json!({
                        "run_id": hit.run_id,
                        "revision": hit.revision,
                        "kind": hit.kind.label(),
                        "created_at_ms": hit.created_at_ms,
                        "age": hit.created_at_ms.map(|at| agents::short_age(now, at)),
                        "snippet": hit.snippet,
                        "run_title": run.map(|run| &run.title),
                        "agent": run.map(|run| &run.kind),
                    })
                })
                .collect();
            Ok(json!({
                "query": query,
                "scope": scope(),
                "count": matches.len(),
                "matches": matches,
                "truncated": found.truncated,
            }))
        },
        _ => Err(format!("unknown archive operation {op}")),
    }
}

/// Print the outcome and let the waiting command finish, even when printing it failed.
fn reply(caller: String, structured: bool, outcome: Result<Value, String>, host: &mut Host<'_>) {
    let mut answer = match (structured, outcome) {
        (true, Ok(data)) => json!({"ok": true, "data": data}),
        (true, Err(error)) => json!({"ok": false, "error": error}),
        (false, outcome) => outcome.unwrap_or_else(Value::String),
    };
    // Object order otherwise depends on which serde_json features the build unifies.
    answer.sort_all_objects();
    let text = match answer {
        Value::String(text) => text,
        answer => answer.to_string(),
    };
    for command in [
        PluginCommand::CliPipeOutput(caller.clone(), format!("{text}\n")),
        PluginCommand::UnblockCliPipeInput(caller),
    ] {
        let sent = host.command(command);
        logged("answering the CLI", sent, host);
    }
}

// ---------------------------------------------------------------------------
// Host calls
// ---------------------------------------------------------------------------

/// The value, or `None` after logging what failed.
fn logged<T, E: std::fmt::Display>(
    doing: &str,
    result: Result<T, E>,
    host: &mut Host<'_>,
) -> Option<T> {
    result
        .map_err(|error| host.log(&format!("project-store: {doing}: {error}")))
        .ok()
}

fn unit(command: PluginCommand, host: &mut Host<'_>) -> Result<(), Error> {
    host.command(command).map(drop)
}

fn subscribe(event: EventType, host: &mut Host<'_>) -> Result<(), Error> {
    unit(PluginCommand::Subscribe([event].into()), host)
}

fn arm_timer(host: &mut Host<'_>) -> Result<(), Error> {
    let delay = FractionalSeconds::new(RETRY_SECONDS);
    unit(PluginCommand::SetTimeout(delay), host)
}

fn subscribe_to_agents(host: &mut Host<'_>) {
    let request = PluginCommand::MessageToPlugin(service_api::subscribe(None));
    let sent = unit(request, host);
    logged("subscribing to agent snapshots", sent, host);
}

/// The session's agent service, or `None` while there is none or more than one.
fn agent_service(host: &mut Host<'_>) -> Option<PluginId> {
    let request = PluginCommand::GetPluginIdsForUrl(SERVICE_LOCATION.into());
    let ids = host.call(request, |reply| match reply {
        TypedReply::Plugins(ids) => Some(ids),
        _ => None,
    });
    service_api::service_from_ids(&logged("finding the agent service", ids, host)?)
}

#[cfg(test)]
#[path = "unit/plugin.rs"]
mod tests;
