//! Read-only archive access on the native palette worker.
use super::super::{agent_control, agent_launch::PreparedAgent};
use super::launch;
use agent_proto::{
    agents::{AgentRunHeader, RunOutcome},
    run_history as history, store,
};
use std::{
    cell::{OnceCell, RefCell},
    collections::{BTreeMap, BTreeSet},
    path::Path,
    sync::atomic,
};
use yinz_bus::command_palette::{AgentReply, AgentRequest};
use yinz_bus::command_palette::{
    HistoryAction, HistoryEvent, HistoryHeader, HistoryReply, HistoryRow, PromptRecord,
    RecordedConversation,
};
use yinz_bus::thread_bus::ThreadSenders;
use yinz_ipc::probe::SessionProbe;
use yinz_runtime::errors::prelude::*;
use yinz_session::sessions::{
    get_sessions_with_status, read_session_state, session_status, validate_session_name,
};
use yinz_storage::data_access::DataAccess;
use yinz_tile::prelude::*;
use yinz_types::agent::{AgentInfo, AgentSpawnSpec, AgentState};

#[path = "palette_archive.rs"]
mod archive;

struct Reader<'a>(&'a DataAccess);
impl store::Backend for Reader<'_> {
    fn fetch(&self, request: &FetchRequest) -> Result<DataRows, String> {
        self.0
            .plugin_data()
            .fetch(store::SHARED, request)
            .or_else(|e| match e {
                DataError::UnknownEntity(_) => Ok(Default::default()),
                e => Err(e),
            })
            .map_err(|e| e.to_string())
    }
    fn count(&self, request: &FetchRequest) -> Result<u64, String> {
        self.0
            .plugin_data()
            .count(store::SHARED, request)
            .or_else(|e| match e {
                DataError::UnknownEntity(_) => Ok(0),
                e => Err(e),
            })
            .map_err(|e| e.to_string())
    }
    fn define(&self, _: &EntityDef) -> Result<DataSchemaInfo, String> {
        Err("Read-only archive".into())
    }
    fn apply(&self, _: Vec<Mutation>) -> Result<ApplyReport, WriteError> {
        Err(WriteError::Failed("Read-only archive".into()))
    }
    fn watch(&self, _: &FetchRequest, _: WatchMode) -> Result<DataWatchHandle, String> {
        Err("Read-only archive".into())
    }
}

/// What one request has found out about the sessions that own active runs.
struct Sessions<'a> {
    /// `None` leaves every session's state unknown.
    context: Option<&'a yinz_runtime::RuntimeContext>,
    stopped: RefCell<BTreeMap<SessionName, bool>>,
    directories: RefCell<BTreeMap<String, bool>>,
    /// `None` inside when it could not be found out.
    remaining: OnceCell<Option<Remaining>>,
}

/// What still runs on this host, in any session.
struct Remaining {
    /// Sessions with a pane process. A server that is killed outright leaves its panes running.
    sessions: BTreeSet<SessionName>,
    /// The agents in every session that is running or has a pane process.
    agents: Vec<AgentInfo>,
}

impl Remaining {
    fn read(paths: &yinz_runtime::RuntimePaths) -> Result<Self> {
        let state = yinz_bus::background_jobs::session_scan_state()
            .context("this session's agents are not known yet")?;
        // In memory, because the saved state of this session can lag.
        let info = state
            .current_session_info
            .lock()
            .map_err(|_| anyhow!("session state lock poisoned"))?
            .clone();
        if info.name.is_empty() {
            bail!("this session's agents are not known yet");
        }
        let mut sessions = crate::pty_host::cli::sessions_with_processes(paths.socket_dir())
            .context("cannot tell which panes are still running")?;
        let running = get_sessions_with_status(paths)
            .map_err(std::io::Error::from)
            .context("cannot list the running sessions")?;
        let mut others: BTreeSet<_> = running
            .into_iter()
            .filter(|(_, _, status)| *status != SessionProbe::Absent)
            .map(|(name, _, _)| name)
            .chain(sessions.current.iter().cloned())
            .collect();
        let current = info.name.clone();
        others.remove(&current);
        let mut agents = live_agents(info, &mut sessions.adopted);
        for name in others {
            let info = read_session_state(&current, &name, paths.session_info_dir())
                .with_context(|| format!("cannot tell which agents session {name} has"))?;
            agents.extend(live_agents(info, &mut sessions.adopted));
        }
        // An adopted pane can share a conversation with a run owned by a third session.
        if !sessions.adopted.is_empty() {
            bail!("an adopted pane has not reported its conversation");
        }
        sessions.current.append(&mut sessions.previous);
        Ok(Self {
            sessions: sessions.current,
            agents,
        })
    }

    fn may_have_agent_on(&self, run: &AgentRunHeader) -> bool {
        self.sessions.contains(&run.yinz_session_name)
            || self.agents.iter().any(|agent| {
                agent.history_run().as_ref() == Some(&run.id)
                    || agent.kind == run.kind
                        && !run.session_id.is_empty()
                        && agent.session_id.as_ref() == Some(&run.session_id)
            })
    }
}

fn live_agents(info: SessionInfo, adopted: &mut BTreeSet<(SessionName, u32)>) -> Vec<AgentInfo> {
    let panes = info.panes.panes.into_values().flatten();
    panes
        .filter(|pane| !pane.process.exited)
        .filter_map(|pane| {
            let agent = pane.process.agent?;
            if let crate::PaneId::Terminal(id) = pane.id
                && !adopted.is_empty()
                && agent.history_run().is_some()
            {
                adopted.remove(&(info.name.clone(), id.get()));
            }
            (agent.state != AgentState::Exited).then_some(agent)
        })
        .collect()
}

impl<'a> Sessions<'a> {
    fn new(senders: &'a ThreadSenders) -> Self {
        Self {
            context: senders.context().ok().map(|context| &**context),
            stopped: RefCell::default(),
            directories: RefCell::default(),
            remaining: OnceCell::new(),
        }
    }

    /// Whether this session is known not to be running, by the test that offers interrupted
    /// sessions for recovery. One that does not answer, or cannot be asked, can still be running.
    fn has_stopped(&self, name: &SessionName) -> bool {
        let Some(context) = self.context else {
            return false;
        };
        if let Some(stopped) = self.stopped.borrow().get(name) {
            return *stopped;
        }
        let is_current = yinz_bus::background_jobs::session_scan_state().is_some_and(|state| {
            let current = state.current_session_name.lock();
            current.map_or(true, |current| *current == *name)
        });
        let stopped = !is_current
            && validate_session_name(name.as_str()).is_ok()
            && session_status(&context.paths, name) == Ok(SessionProbe::Absent);
        self.stopped.borrow_mut().insert(name.clone(), stopped);
        stopped
    }

    /// Whether the session that owns this run is known to have stopped with no agent left on the
    /// run. Another session can have the same conversation open.
    fn is_abandoned(&self, run: &AgentRunHeader) -> bool {
        let Some(context) = self.context else {
            return false;
        };
        self.has_stopped(&run.yinz_session_name)
            && self
                .remaining
                .get_or_init(|| {
                    Remaining::read(&context.paths)
                        .inspect_err(|error| {
                            log::warn!("Not offering to resume active runs: {error:#}")
                        })
                        .ok()
                })
                .as_ref()
                .is_some_and(|remaining| !remaining.may_have_agent_on(run))
    }

    fn may_be_live(&self, run: &AgentRunHeader) -> bool {
        let unknown = HostId::default();
        let host = self.context.map_or(&unknown, |context| &context.host_id);
        agent_proto::launch::may_be_live(run, host, |_| self.is_abandoned(run))
    }

    // Listing a candidate and activating it use the same checks. Activation
    // always reads the header and checks the provider and directory again.
    fn resume_plan<'h>(
        &self,
        h: &'h AgentRunHeader,
    ) -> Result<(&'h str, &'h str, yinz_types::command::CommandToRun), String> {
        let context = self.context.ok_or("Runtime context unavailable")?;
        let cwd =
            agent_proto::launch::resume_directory(h, &context.host_id, |_| self.is_abandoned(h))?;
        if h.host.is_none()
            && !*self
                .directories
                .borrow_mut()
                .entry(cwd.to_owned())
                .or_insert_with(|| Path::new(cwd).is_dir())
        {
            return Err("Recorded directory no longer exists".into());
        }
        let kind = yinz_agent_runtime::restart::recorded_kind(&h.kind)?;
        let command = yinz_agent_runtime::launch::resume_command(
            kind,
            &h.session_id,
            Some(cwd),
            h.host.as_deref(),
            h.bubblewrap.as_deref(),
        )?;
        Ok((kind, cwd, command))
    }

    /// The outcome to show. An active run whose session has stopped has no agent.
    fn outcome(&self, run: &AgentRunHeader) -> String {
        if run.outcome == RunOutcome::Active && !self.may_be_live(run) {
            return "Session stopped".into();
        }
        format!("{:?}", run.outcome)
    }
}

pub(crate) fn retained_run_header(
    data: &DataAccess,
    id: &str,
) -> Result<Option<AgentRunHeader>, String> {
    history::run_header(&Reader(data), id)
}

fn row(
    id: String,
    label: impl Into<String>,
    description: String,
    action: HistoryAction,
) -> HistoryRow {
    let label = label.into();
    HistoryRow {
        label: if label.is_empty() { id.clone() } else { label },
        id,
        description,
        action,
    }
}
fn run_action(id: &str, from: Option<u64>) -> HistoryAction {
    HistoryAction::Run {
        id: id.into(),
        from,
        query: String::new(),
    }
}

fn unavailable_history() -> AgentReply {
    AgentReply::History(HistoryReply::Run {
        header: HistoryHeader {
            name: "Recorded history unavailable".into(),
            details: "No recorded history".into(),
            ..Default::default()
        },
        suppressed_result_revisions: vec![],
        activity_ranges: vec![],
        events: vec![],
        rows: vec![],
        status: "No recorded history".into(),
    })
}

/// Both lists use all recorded prompts, including automated ones. Only the
/// reply preview may be restricted to the main conversation.
pub(super) fn list_history(
    data: &DataAccess,
    source: &yinz_bus::command_palette::AgentRunSource,
    main_only: bool,
    labels: &mut yinz_bus::command_palette::AgentLabels,
) -> Result<(), String> {
    let Some(entries) = owned_entries(data, source)? else {
        return Ok(());
    };
    let prompts = store::Backend::fetch(
        &Reader(data),
        &entries
            .clone()
            .filter(Pred::eq("kind", "prompt"))
            .select(["created_at_ms"])
            .sort_by("created_at_ms", SortDir::Desc)
            .limit(1),
    )?;
    labels.last_prompt_at_ms = match prompts
        .rows
        .first()
        .and_then(|row| prompts.get(row, "created_at_ms"))
    {
        Some(DataValue::Int(at)) => Some(*at),
        _ => None,
    };
    let filter = ReplyFilter {
        main_only,
        ..Default::default()
    };
    let reply = read_assistant_reply(data, entries, &filter, main_only)?;
    labels.last_reply = reply.map(|reply| {
        let plain: String = reply
            .text
            .chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .collect();
        let normalized = plain.split_whitespace().collect::<Vec<_>>().join(" ");
        let mut chars = normalized.chars();
        yinz_bus::command_palette::AgentReplyPreview {
            revision: reply.revision,
            created_at_ms: reply.created_at_ms,
            text: chars.by_ref().take(512).collect(),
            truncated: chars.next().is_some(),
        }
    });
    Ok(())
}

#[derive(Default, Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ReplyFilter {
    #[serde(default)]
    pub main_only: bool,
    pub query: Option<String>,
    pub revision: Option<i64>,
    pub after: Option<i64>,
    pub turn: Option<String>,
}

#[derive(serde::Serialize)]
pub(crate) struct AssistantReply {
    revision: u64,
    #[serde(skip)]
    created_at_ms: Option<i64>,
    text: String,
}

pub(crate) fn assistant_reply(
    data: &DataAccess,
    source: &yinz_bus::command_palette::AgentRunSource,
    filter: &ReplyFilter,
) -> Result<Option<AssistantReply>, String> {
    let Some(entries) = owned_entries(data, source)? else {
        return Ok(None);
    };
    read_assistant_reply(data, entries, filter, false)
}

/// The run header must belong to this host and session in the shared archive.
fn owned_entries(
    data: &DataAccess,
    source: &yinz_bus::command_palette::AgentRunSource,
) -> Result<Option<FetchRequest>, String> {
    use agent_proto::agents::rows;
    let backend = Reader(data);
    let host = if source.include_legacy {
        store::host_or_legacy(&source.host_id)
    } else {
        Pred::eq("host_id", &source.host_id)
    };
    let owned = FetchRequest::entity(rows::RUN_ENTITY)
        .filter(Pred::eq("uid", source.id.clone()))
        .filter(host.clone())
        .filter(Pred::eq("yinz_session_name", source.session.clone()))
        .select(["uid"])
        .limit(1);
    if store::Backend::fetch(&backend, &owned)?.is_empty() {
        return Ok(None);
    }
    Ok(Some(
        FetchRequest::entity(rows::ENTRY_ENTITY)
            .filter(Pred::eq("run_id", source.id.clone()))
            .filter(host),
    ))
}

/// Validate the header before reading text. Use the retained row for full text,
/// but require it to still be a visible, single main-conversation event.
pub(crate) fn action_event(
    data: &DataAccess,
    source: &yinz_bus::command_palette::AgentRunSource,
    agent: &yinz_bus::web::WebAgentRef,
    revision: u64,
) -> Result<Option<agent_proto::agents::RunEntry>, String> {
    use agent_proto::{agents::rows, conversation};
    let backend = Reader(data);
    let Some(header) = history::run_header(&backend, &source.id)? else {
        return Ok(None);
    };
    if source.host_id.is_empty()
        || header.id != source.id
        || header.host_id != source.host_id
        || header.yinz_session_name != source.session
        || header.kind != agent.kind
        || header.session_id != agent.session_id
        || !(1..=9_007_199_254_740_991).contains(&revision)
    {
        return Ok(None);
    }
    let fetched = store::Backend::fetch(
        &backend,
        &FetchRequest::entity(rows::ENTRY_ENTITY)
            .filter(Pred::eq("run_id", source.id.as_str()))
            .filter(Pred::eq("host_id", &source.host_id))
            .filter(conversation::visible_entry())
            .filter(Pred::eq("revision", revision as i64))
            .limit(1),
    )?;
    if fetched.truncated {
        return Ok(None);
    }
    let Some(entry) = rows::entries_from_rows(&fetched)
        .remove(&source.id)
        .and_then(|mut entries| entries.pop())
    else {
        return Ok(None);
    };
    use agent_proto::agents::RunEntryKind;
    if entry.worker().is_some()
        || matches!(
            entry.kind,
            RunEntryKind::ToolCall | RunEntryKind::ToolResult
        )
    {
        return Ok(None);
    }
    if entry.kind != RunEntryKind::Result {
        return Ok(Some(entry));
    }
    // A later delivery can repair a redundant result with a message. The
    // chronological page ending at this row cannot see that later delivery.
    if conversation::page(&backend, &source.id, None, None, Some(revision))?
        .suppressed_result_revisions
        .contains(&revision)
    {
        return Ok(None);
    }
    let before = conversation::Cursor {
        created_at_ms: entry.created_at_ms,
        revision: revision + 1,
    };
    let page = conversation::page(&backend, &source.id, None, Some(before), None)?;
    Ok((!page.suppressed_result_revisions.contains(&revision)
        && page
            .entries
            .iter()
            .any(|e| e.revision == revision && e.kind == entry.kind))
    .then_some(entry))
}

fn read_assistant_reply(
    data: &DataAccess,
    entries: FetchRequest,
    filter: &ReplyFilter,
    chronological: bool,
) -> Result<Option<AssistantReply>, String> {
    use agent_proto::agents::rows;
    let backend = Reader(data);
    let mut request = entries
        .filter(Pred::is_in("kind", ["message", "result"]))
        .filter(agent_proto::conversation::visible_entry())
        .select(["run_id", "kind", "revision", "text", "created_at_ms"]);
    // The card previews Timeline's chronological tail. A backfilled reply can
    // have a higher delivery revision than the latest message on screen.
    if chronological {
        request = request.sort_by("created_at_ms", SortDir::Desc);
    }
    request = request.sort_by("revision", SortDir::Desc).limit(1);
    let main_only = filter.main_only || filter.turn.is_some();
    if main_only {
        request = request.filter(Pred::is_null("worker_id")).select(["tool"]);
    }
    if let Some(query) = &filter.query {
        request = request.filter(Pred::contains("text", query));
    }
    if let Some(revision) = filter.revision {
        request = request.filter(Pred::eq("revision", revision));
    }
    if let Some(after) = filter.after {
        request = request.filter(Pred::gt("revision", after));
    }
    if let Some(turn) = &filter.turn {
        request = request.filter(Pred::eq("conversation_turn_id", turn.as_str()));
    }
    // Consume each request so every path that skips a worker or blank reply
    // has to choose the next page explicitly.
    let mut next = Some(request.clone());
    while let Some(query) = next {
        let page = store::Backend::fetch(&backend, &query)?;
        let Some(entry) = rows::entries_from_rows(&page)
            .into_values()
            .flatten()
            .next()
        else {
            return Ok(None);
        };
        // Legacy rows can identify a worker in the text or tool alone, as in Timeline.
        if (!main_only || entry.worker().is_none())
            && entry
                .text
                .chars()
                .any(|c| !c.is_control() && !c.is_whitespace())
        {
            return Ok(Some(AssistantReply {
                revision: entry.revision,
                created_at_ms: entry.created_at_ms,
                text: entry.text,
            }));
        }
        next = page.truncated.then(|| {
            let before = if chronological {
                agent_proto::conversation::Cursor {
                    created_at_ms: entry.created_at_ms,
                    revision: entry.revision,
                }
                .before()
            } else {
                Pred::lt("revision", entry.revision)
            };
            request.clone().filter(before)
        });
    }
    Ok(None)
}

/// Every distinct prompt in the archive, described for the palette's picker.
pub(crate) fn prompt_library(data: &DataAccess) -> Result<Vec<PromptRecord>, String> {
    let now_ms = agent_proto::agents::now_ms();
    Ok(history::prompt_library(&Reader(data))?
        .into_iter()
        .map(|prompt| {
            let uses = (prompt.uses > 1).then(|| format!("{}×", prompt.uses));
            prompt_record(prompt, now_ms, uses)
        })
        .collect())
}

/// The newest distinct prompts that match `query`, each with the id that [`prompt_text`] takes,
/// described for the web app's picker. How often each was used is left out, because only the
/// archive's newest rows were read.
pub(crate) fn recent_prompts(
    data: &DataAccess,
    query: &str,
    limit: usize,
) -> Result<Vec<(i64, PromptRecord)>, String> {
    let now_ms = agent_proto::agents::now_ms();
    Ok(history::recent_prompts(&Reader(data), query, limit)?
        .into_iter()
        .map(|prompt| (prompt.id, prompt_record(prompt, now_ms, None)))
        .collect())
}

pub(crate) fn prompt_text(data: &DataAccess, id: i64) -> Result<Option<String>, String> {
    history::prompt_text(&Reader(data), id)
}

fn prompt_record(
    prompt: history::LibraryPrompt,
    now_ms: i64,
    uses: Option<String>,
) -> PromptRecord {
    let age = prompt
        .last_used_ms
        .map(|at| agent_proto::agents::short_age(now_ms, at));
    let parts: Vec<_> = [prompt.agent, age, uses].into_iter().flatten().collect();
    PromptRecord {
        text: prompt.text,
        description: parts.join(" · "),
    }
}

pub(super) fn execute(
    request: &AgentRequest,
    action: &HistoryAction,
    senders: &ThreadSenders,
    data: &DataAccess,
) -> Result<AgentReply, String> {
    if !request.active.load(atomic::Ordering::Acquire) {
        return Err("Archive request cancelled".into());
    }
    let sessions = Sessions::new(senders);
    match action {
        HistoryAction::Run { id, from, query } if query.is_empty() => {
            return conversation_refresh(
                request,
                &Reader(data),
                &sessions,
                id,
                ConversationRead {
                    after: *from,
                    ..Default::default()
                },
            );
        },
        HistoryAction::Conversation {
            id,
            worker,
            before,
            after_revision,
        } => {
            return conversation_refresh(
                request,
                &Reader(data),
                &sessions,
                id,
                ConversationRead {
                    worker: worker.as_deref(),
                    before: *before,
                    after: *after_revision,
                    ..Default::default()
                },
            )
        },
        HistoryAction::Tools { id, range, before } => {
            return conversation_refresh(
                request,
                &Reader(data),
                &sessions,
                id,
                ConversationRead {
                    worker: range.worker.as_deref(),
                    before: *before,
                    tools: Some(range),
                    ..Default::default()
                },
            )
        },
        HistoryAction::Workers { id } => {
            let workers = agent_proto::conversation::workers(&Reader(data), id)?;
            return Ok(AgentReply::History(HistoryReply::Rows {
                archive: BTreeMap::new(),
                rows: workers
                    .into_iter()
                    .map(|worker| {
                        row(
                            worker.clone(),
                            format!("Worker {worker}"),
                            String::new(),
                            HistoryAction::Conversation {
                                id: id.clone(),
                                worker: Some(worker),
                                before: None,
                                after_revision: None,
                            },
                        )
                    })
                    .collect(),
                status: "Workers · Enter opens attributed conversation and activity".into(),
            }));
        },
        HistoryAction::Hit { id, revision } => {
            let fetched = store::Backend::fetch(
                &Reader(data),
                &FetchRequest::entity("agent_run_entry")
                    .filter(Pred::eq("run_id", id.as_str()))
                    .filter(Pred::eq("revision", *revision as i64))
                    .limit(1),
            )?;
            let entry = agent_proto::agents::rows::entries_from_rows(&fetched)
                .remove(id)
                .and_then(|mut es| es.pop())
                .ok_or("Event no longer retained")?;
            let before = Some(agent_proto::conversation::Cursor {
                created_at_ms: entry.created_at_ms,
                revision: entry.revision.saturating_add(1),
            });
            let range = matches!(
                entry.kind,
                agent_proto::agents::RunEntryKind::ToolCall
                    | agent_proto::agents::RunEntryKind::ToolResult
            )
            .then(|| agent_proto::conversation::Range {
                start: None,
                end: None,
                worker: entry.worker(),
            });
            let mut reply = conversation_refresh(
                request,
                &Reader(data),
                &sessions,
                id,
                ConversationRead {
                    worker: entry.worker().as_deref(),
                    before,
                    tools: range.as_ref(),
                    after: None,
                },
            )?;
            if let AgentReply::History(HistoryReply::Run { rows, .. }) = &mut reply {
                rows.push(row(
                    "context".into(),
                    "",
                    String::new(),
                    match range {
                        Some(range) => HistoryAction::Tools {
                            id: id.clone(),
                            range,
                            before,
                        },
                        None => HistoryAction::Conversation {
                            id: id.clone(),
                            worker: entry.worker(),
                            before,
                            after_revision: None,
                        },
                    },
                ));
            }
            return Ok(reply);
        },
        _ => {},
    }
    let timestamp = |ms| request.timezone.timestamp(ms);
    let backend = Reader(data);
    let projects = project_data::projects::from_rows(&agent_control::projects(data)?);
    let reply = match action {
        HistoryAction::Hit { .. }
        | HistoryAction::Conversation { .. }
        | HistoryAction::Workers { .. }
        | HistoryAction::Tools { .. } => unreachable!("handled above"),
        HistoryAction::Search(query) => {
            archive::search(request, &backend, &sessions, &projects, query, None)?
        },
        HistoryAction::ResumeSearch { query, scope } => {
            yinz_agent_runtime::provider::with_current_snapshot(|| {
                archive::search(request, &backend, &sessions, &projects, query, Some(scope))
            })?
        },
        HistoryAction::Run { id, from, query } => {
            let Some(h) = history::run_header(&backend, id)? else {
                return Ok(unavailable_history());
            };
            let metadata = run_details(&h, &timestamp);
            let mut rows = Vec::new();
            if !sessions.may_be_live(&h) {
                rows.push(row(
                    "resume".into(),
                    "Resume",
                    "Launch and focus a new pane in the recorded directory".into(),
                    HistoryAction::Resume { id: id.clone() },
                ));
            }
            for (key, label, target) in [
                ("previous", "Previous run", &h.previous_run_id),
                ("origin", "Original run", &h.origin_run_id),
            ] {
                if let Some(target) = target {
                    rows.push(row(
                        key.into(),
                        label,
                        target.clone(),
                        run_action(target, None),
                    ));
                }
            }
            rows.push(row(
                "latest".into(),
                "Latest / Refresh",
                String::new(),
                run_action(id, None),
            ));
            let mut events = Vec::new();
            let (hits, next) = history::search_run_page(&backend, id, query, from.unwrap_or(1))?;
            if let Some(next) = next {
                rows.push(row(
                    "continue".into(),
                    "Searching history…",
                    String::new(),
                    HistoryAction::Run {
                        id: id.clone(),
                        from: Some(next),
                        query: query.clone(),
                    },
                ));
            }
            let status = "Matching retained events".into();
            for hit in hits {
                events.push(HistoryEvent {
                    range: None,
                    revision: hit.revision,
                    tool_calls: 0,
                    created_at_ms: hit.created_at_ms,
                    kind: hit.kind.label().into(),
                    time: timestamp(hit.created_at_ms),
                    markdown: if matches!(
                        hit.kind,
                        agent_proto::agents::RunEntryKind::ToolCall
                            | agent_proto::agents::RunEntryKind::ToolResult
                    ) {
                        hit.snippet.clone()
                    } else {
                        yinz_tile_markdown::escape_inline(&hit.snippet)
                    },
                    truncated: true,
                });
                rows.push(row(
                    format!("event:{}", hit.revision),
                    format!("{} · {}", hit.revision, hit.kind.label()),
                    hit.snippet,
                    HistoryAction::Hit {
                        id: id.clone(),
                        revision: hit.revision,
                    },
                ));
            }
            events.sort_by_key(|event| event.revision);
            HistoryReply::Run {
                header: HistoryHeader {
                    name: if h.title.is_empty() {
                        h.id.clone()
                    } else {
                        h.title.clone()
                    },
                    settings: h.settings.clone(),
                    status: format!("{} · {}", h.kind, sessions.outcome(&h)),
                    location: format!(
                        "{} · {}",
                        h.yinz_session_name,
                        h.cwd.as_deref().unwrap_or("Directory unavailable")
                    ),
                    started: timestamp(Some(h.started_at_ms)),
                    details: metadata,
                    task: h.title.clone(),
                    session_id: if h.session_id.is_empty() {
                        format!("run {}", h.id)
                    } else {
                        format!("session {}", h.session_id)
                    },
                    project: agent_proto::agents::checkout_location(
                        h.host.as_deref(),
                        h.cwd.as_deref(),
                    )
                    .and_then(|location| project_data::projects::for_cwd(&projects, &location))
                    .map(|project| project.name.clone())
                    .unwrap_or_default(),
                    usage: None,
                    ..Default::default()
                },
                suppressed_result_revisions: vec![],
                activity_ranges: vec![],
                events,
                rows,
                status,
            }
        },
        HistoryAction::Event { id, revision } => {
            return read_event(data, id, *revision)
                .map(AgentReply::History)
                .map_err(|error| error.to_string());
        },
        HistoryAction::Resume { id } => {
            let h = history::run_header(&backend, id)?.ok_or("Run no longer retained")?;
            let context = senders.context().map_err(|error| format!("{error:#}"))?;
            return yinz_agent_runtime::provider::with_current_snapshot(|| {
                let (kind, cwd, mut command) = sessions.resume_plan(&h)?;
                if !command.target.is_remote() {
                    yinz_agent_runtime::pi::prepare_command(
                        &mut command,
                        &context.paths.agent_environment(),
                    )?;
                } else {
                    yinz_agent_runtime::pi::strip_extension(&mut command.args);
                }
                let spec = AgentSpawnSpec {
                    kind: Some(kind.to_owned()),
                    ..Default::default()
                };
                launch(request, senders, data, spec, |_, _| {
                    Ok(PreparedAgent {
                        git: Vec::new(),
                        command,
                        cwd: cwd.into(),
                        branch: None,
                        requested_branch: None,
                        reused: false,
                    })
                })
            });
        },
    };
    Ok(AgentReply::History(reply))
}

#[derive(Clone, Copy, Default)]
struct ConversationRead<'a> {
    worker: Option<&'a str>,
    before: Option<agent_proto::conversation::Cursor>,
    after: Option<u64>,
    tools: Option<&'a agent_proto::conversation::Range>,
}
/// What every page of one request shows about its run.
struct OpenedRun {
    header: AgentRunHeader,
    latest: u64,
    may_be_live: bool,
    outcome: String,
}
fn conversation_refresh(
    request: &AgentRequest,
    backend: &impl store::Backend,
    sessions: &Sessions,
    id: &str,
    read: ConversationRead<'_>,
) -> Result<AgentReply, String> {
    let Some(header) = history::run_header(backend, id)? else {
        return Ok(unavailable_history());
    };
    let run = OpenedRun {
        latest: if read.tools.is_none() {
            agent_proto::conversation::latest_revision(backend, id)?
        } else {
            0
        },
        may_be_live: sessions.may_be_live(&header),
        outcome: sessions.outcome(&header),
        header,
    };
    let mut activity = agent_proto::conversation::ActivityReader::new(backend, id);
    let mut view = |read| conversation_view(request, backend, id, &run, read, &mut activity);
    let mut reply = view(read)?;
    if read.after.is_some() {
        // Refresh scoped activity counts at the chronological tail without
        // acknowledging revisions that delivery has not reached yet.
        if let (
            AgentReply::History(HistoryReply::Run {
                events,
                rows,
                activity_ranges,
                suppressed_result_revisions,
                ..
            }),
            AgentReply::History(HistoryReply::Run {
                events: tail,
                suppressed_result_revisions: tail_suppressed,
                activity_ranges: tail_ranges,
                rows: tail_rows,
                ..
            }),
        ) = (
            &mut reply,
            view(ConversationRead {
                after: None,
                ..read
            })?,
        ) {
            events.extend(tail);
            suppressed_result_revisions.extend(tail_suppressed);
            suppressed_result_revisions.sort_unstable();
            suppressed_result_revisions.dedup();
            for range in tail_ranges {
                if !activity_ranges.contains(&range) {
                    activity_ranges.push(range);
                }
            }
            // Both pages have rows such as Resume. A repeated one would be a second button, and
            // each refresh would move the keyboard focus back to the first.
            let mut tail_rows = tail_rows;
            tail_rows.retain(|row| row.id != "received");
            let repeated: BTreeSet<_> = tail_rows.iter().map(|row| row.id.as_str()).collect();
            rows.retain(|row| !repeated.contains(row.id.as_str()));
            rows.extend(tail_rows);
        }
    }
    Ok(reply)
}

fn conversation_view<B: store::Backend>(
    request: &AgentRequest,
    backend: &B,
    id: &str,
    run: &OpenedRun,
    read: ConversationRead<'_>,
    activity: &mut agent_proto::conversation::ActivityReader<'_, B>,
) -> Result<AgentReply, String> {
    let h = &run.header;
    let ConversationRead {
        worker,
        before,
        after,
        tools,
    } = read;
    use agent_proto::conversation::{self, Cursor, Range};
    let page = match tools {
        Some(range) => conversation::tools(backend, id, range, before)?,
        None => conversation::page_with_watermark(backend, id, worker, before, after, run.latest)?,
    };
    let mut rows = Vec::new();
    if tools.is_none() {
        if !run.may_be_live {
            rows.push(row(
                "resume".into(),
                "Resume",
                "Launch and focus a new pane in the recorded directory".into(),
                HistoryAction::Resume { id: id.into() },
            ));
        }
        for (key, label, target) in [
            ("previous", "Previous run", &h.previous_run_id),
            ("origin", "Original run", &h.origin_run_id),
        ] {
            if let Some(target) = target {
                rows.push(row(
                    key.into(),
                    label,
                    target.clone(),
                    run_action(target, None),
                ));
            }
        }
    }
    if let Some(before) = page.earlier {
        let action = match tools {
            Some(range) => HistoryAction::Tools {
                id: id.into(),
                range: range.clone(),
                before: Some(before),
            },
            None => HistoryAction::Conversation {
                id: id.into(),
                worker: worker.map(str::to_owned),
                before: Some(before),
                after_revision: None,
            },
        };
        rows.push(row(
            "earlier".into(),
            "Load earlier messages",
            String::new(),
            action,
        ));
    }
    if worker.is_some() && tools.is_none() {
        rows.push(row(
            "tools".into(),
            "Tools…",
            String::new(),
            HistoryAction::Tools {
                id: id.into(),
                range: Range {
                    start: None,
                    end: None,
                    worker: worker.map(str::to_owned),
                },
                before: None,
            },
        ));
    }
    if tools.is_none() && before.is_none() {
        // Delivery watermark is independent of the chronological conversation cursor.
        rows.push(row(
            "received".into(),
            "",
            String::new(),
            HistoryAction::Conversation {
                id: id.into(),
                worker: worker.map(str::to_owned),
                before: None,
                after_revision: Some(page.latest_received_revision.saturating_add(1)),
            },
        ));
    }
    let mut events = Vec::new();
    let mut activity_ranges = if tools.is_none() && after.is_some() {
        conversation::activity_ranges(backend, id, worker, &page.entries)?
    } else {
        Vec::new()
    };
    let timestamp = |at| request.timezone.timestamp(at);
    let mut start = None;
    for entry in &page.entries {
        let end = Cursor {
            created_at_ms: entry.created_at_ms,
            revision: entry.revision,
        };
        if tools.is_none() && after.is_none() && (start.is_some() || page.earlier.is_none()) {
            let range = Range {
                start,
                end: Some(end),
                worker: worker.map(str::to_owned),
            };
            activity_ranges.push(range);
        }
        start = Some(end);
    }
    if tools.is_none() && after.is_none() {
        activity_ranges.push(Range {
            start,
            end: before,
            worker: worker.map(str::to_owned),
        });
    }
    let mut summaries = activity
        .read(&activity_ranges)?
        .into_iter()
        .zip(&activity_ranges)
        .map(|(summary, range)| {
            summary.map(|activity| activity_event(range, activity, &timestamp))
        });
    if after.is_some() {
        events.extend(summaries.by_ref().flatten());
    }
    for (index, entry) in page.entries.into_iter().enumerate() {
        if tools.is_none() && after.is_none() && (index > 0 || page.earlier.is_none()) {
            events.extend(summaries.next().flatten());
        }
        rows.push(row(
            format!("event:{}", entry.revision),
            "",
            String::new(),
            HistoryAction::Event {
                id: id.into(),
                revision: entry.revision,
            },
        ));
        events.push(HistoryEvent {
            range: None,
            revision: entry.revision,
            tool_calls: 0,
            created_at_ms: entry.created_at_ms,
            kind: entry.kind.label().into(),
            time: timestamp(entry.created_at_ms),
            markdown: if tools.is_some() {
                format!(
                    "{}\n{}",
                    entry.text,
                    entry
                        .tool
                        .as_ref()
                        .map(serde_json::to_string)
                        .transpose()
                        .map_err(|e| e.to_string())?
                        .unwrap_or_default()
                )
            } else {
                entry.text
            },
            truncated: page.shortened.contains(&entry.revision),
        });
    }
    events.extend(summaries.flatten());
    if tools.is_none() && after.is_none() {
        if worker.is_none() {
            rows.push(row(
                "workers".into(),
                "Workers…",
                "Expandable worker conversations and tools".into(),
                HistoryAction::Workers { id: id.into() },
            ));
        }
        rows.push(row(
            "latest".into(),
            "Latest / Refresh",
            String::new(),
            HistoryAction::Conversation {
                id: id.into(),
                worker: worker.map(str::to_owned),
                before: None,
                after_revision: None,
            },
        ));
    }
    if let Some(range) = tools {
        rows.push(row(
            "latest".into(),
            "Latest / Refresh",
            String::new(),
            HistoryAction::Tools {
                id: id.into(),
                range: range.clone(),
                before: None,
            },
        ));
    }
    for event in events.iter().filter(|e| e.kind == "tools") {
        if let Some(range) = &event.range {
            rows.push(row(
                format!("event:{}", event.revision),
                "",
                String::new(),
                HistoryAction::Tools {
                    id: id.into(),
                    range: range.clone(),
                    before: None,
                },
            ));
        }
    }
    Ok(AgentReply::History(HistoryReply::Run {
        header: HistoryHeader {
            name: worker
                .map(|w| format!("Worker {w}"))
                .unwrap_or_else(|| h.title.clone()),
            settings: h.settings.clone(),
            status: format!("{} · {}", h.kind, run.outcome),
            location: format!(
                "{} · {}",
                h.yinz_session_name,
                h.cwd.as_deref().unwrap_or("Directory unavailable")
            ),
            started: timestamp(Some(h.started_at_ms)),
            recorded: Some(Box::new(RecordedConversation {
                run: h.id.clone(),
                host_id: h.host_id.clone(),
                session: h.yinz_session_name.clone(),
                kind: h.kind.clone(),
                session_id: h.session_id.clone(),
            })),
            session_id: format!("session {}", h.session_id),
            task: h.title.clone(),
            details: run_details(h, &timestamp),
            project: agent_proto::agents::checkout_location(h.host.as_deref(), h.cwd.as_deref())
                .and_then(|location| {
                    project_data::projects::for_cwd(
                        &project_data::projects::from_rows(
                            &backend
                                .fetch(&FetchRequest::entity("project").limit(1000))
                                .ok()?,
                        ),
                        &location,
                    )
                    .map(|p| p.name.clone())
                })
                .unwrap_or_default(),
            ..Default::default()
        },
        suppressed_result_revisions: page.suppressed_result_revisions,
        activity_ranges,
        events,
        rows,
        status: if tools.is_some() {
            "Retained tool details · 30 records per page"
        } else {
            "Conversation · Search includes retained tools and workers"
        }
        .into(),
    }))
}
fn activity_event(
    range: &agent_proto::conversation::Range,
    activity: agent_proto::conversation::Activity,
    timestamp: &impl Fn(Option<i64>) -> String,
) -> HistoryEvent {
    HistoryEvent {
        revision: activity.first.revision,
        tool_calls: activity.tool_calls,
        kind: "tools".into(),
        time: timestamp(activity.first.created_at_ms),
        created_at_ms: activity.first.created_at_ms,
        markdown: String::new(),
        truncated: false,
        range: Some(range.clone()),
    }
}

fn run_details(h: &AgentRunHeader, timestamp: &impl Fn(Option<i64>) -> String) -> String {
    format!("Run: {}\nProvider: {}\nTitle: {}\nAgent session: {}\nSession: {}\nHost: {}\nPane: {}\nDirectory: {}\nExecution target: {}\nStarted: {}\nEnded: {}\nOutcome: {:?}\nRevision: {}\nSummary: {}\nPrevious run: {}\nOriginal run: {}",
                h.id, h.kind, h.title, h.session_id, h.yinz_session_name, h.host_id, h.pane_id,
                h.cwd.as_deref().unwrap_or("Unavailable"), h.host.as_deref().unwrap_or("local"), timestamp(Some(h.started_at_ms)),
                timestamp(h.ended_at_ms), h.outcome, h.revision,
                h.summary.as_ref().map(|s| s.text.as_str()).unwrap_or("Unavailable"), h.previous_run_id.as_deref().unwrap_or("Unavailable"), h.origin_run_id.as_deref().unwrap_or("Unavailable"))
}

#[derive(Debug)]
pub(crate) enum RetainedEventError {
    NotFound,
    Failed(String),
}
impl std::fmt::Display for RetainedEventError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound => f.write_str("Event no longer retained"),
            Self::Failed(e) => f.write_str(e),
        }
    }
}
pub(crate) fn read_event(
    data: &DataAccess,
    id: &str,
    revision: u64,
) -> Result<HistoryReply, RetainedEventError> {
    let backend = Reader(data);
    // Read the exact retained event without the multi-entry preview budget.
    let fetched = store::Backend::fetch(
        &backend,
        &FetchRequest::entity(agent_proto::agents::rows::ENTRY_ENTITY)
            .filter(Pred::eq("run_id", id))
            .filter(agent_proto::conversation::visible_entry())
            .filter(Pred::eq("revision", revision as i64))
            .limit(1),
    )
    .map_err(RetainedEventError::Failed)?;
    let entry = agent_proto::agents::rows::entries_from_rows(&fetched)
        .remove(id)
        .and_then(|mut entries| entries.pop())
        .ok_or(RetainedEventError::NotFound)?;
    if fetched.truncated {
        return Err(RetainedEventError::Failed(
            "Retained event exceeds the store read limit".into(),
        ));
    }
    // Reader find searches the sanitized retained event, including structured
    // output. Only multi-event pages need the additional preview limits.
    let tool = entry
        .tool
        .as_ref()
        .map(serde_json::to_string_pretty)
        .transpose()
        .map_err(|e| RetainedEventError::Failed(format!("Cannot format tool details: {e}")))?
        .unwrap_or_default();
    Ok(HistoryReply::Reader {
        header: entry.kind.label().into(),
        markdown: entry.text,
        tool,
    })
}
