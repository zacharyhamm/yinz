//! Native, bounded adapter over the terminal palette's live data and archive readers.
//! This runs on the counted, pause-aware AgentView worker owned by the plugin thread.
use super::{agent_control, palette_agents};
use crate::web_host::PublishedCard;
use palette_agents::history;
#[path = "web_section_action.rs"]
pub(crate) mod section_action;
use agent_proto::run_history::{snippet, SNIPPET_CHARS};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    borrow::Cow,
    cell::RefCell,
    collections::{BTreeMap, HashSet},
    io::{self, Read},
    path::Path,
    sync::{atomic::AtomicBool, Arc},
    time::{Duration, Instant},
};
use yinz_bus::{
    command_palette::{
        self as palette, AgentAction, AgentReply, HistoryAction, HistoryReply, PromptRecord,
    },
    screen::ScreenInstruction,
    thread_bus::ThreadSenders,
    web::{
        AgentViewCall, MoveDestination, WebAgentRef, WebFocusError, WebLiveAgent, WebManageAction,
        WebManageResult,
    },
};
use yinz_runtime::fs_beneath::{open_beneath, open_root};
use yinz_storage::data_access::DataAccess;
use yinz_types::{
    agent::{
        control::{
            valid_web_identity, AgentOutcome, AgentRequest, AgentResponse, ProviderUsage,
            ProviderUsageStatus, WebAgentAction, WebTerminalInput, PEER_DETAIL_PREFIX,
        },
        history::{Cursor, Range},
    },
    data::WebAgentCard,
    internal_ids::ClientId,
    web::MAX_RESPONSE_BODY,
};

const MAX_TOOL_PREVIEW_BYTES: usize = 64 * 1024;

#[derive(Default)]
struct ToolPreviewWriter(Vec<u8>);

impl io::Write for ToolPreviewWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > MAX_TOOL_PREVIEW_BYTES - self.0.len() {
            return Err(io::ErrorKind::FileTooLarge.into());
        }
        self.0.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn tool_input_preview(input: &Value) -> serde_json::Result<String> {
    let mut pretty = ToolPreviewWriter::default();
    match serde_json::to_writer_pretty(&mut pretty, input) {
        Ok(()) => String::from_utf8(pretty.0).map_err(|error| {
            serde_json::Error::io(io::Error::new(io::ErrorKind::InvalidData, error))
        }),
        Err(error) if error.io_error_kind() == Some(io::ErrorKind::FileTooLarge) => {
            drop(pretty);
            serde_json::to_string(input)
        },
        Err(error) => Err(error),
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct WebLaunch {
    submission_id: String,
    kind: String,
    project: String,
    checkout: Checkout,
    group: Option<u32>,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Operation {
    List {
        #[serde(default)]
        pane_annotation_keys: Vec<String>,
    },
    LaunchChoices {
        project: Option<String>,
    },
    Launch(WebLaunch),
    Dupe {
        submission_id: String,
        agent: WebAgentRef,
    },
    Fork {
        submission_id: String,
        agent: WebAgentRef,
        kind: String,
    },
    LaunchStatus {
        submission_id: String,
        agent: WebAgentRef,
    },
    Destinations {
        agent: WebAgentRef,
    },
    Move {
        agent: WebAgentRef,
        destination: MoveDestination,
    },
    Close {
        agent: WebAgentRef,
    },
    History {
        #[serde(default)]
        pane_annotation_keys: Vec<String>,
        agent: Option<String>,
        run: String,
        from: Option<u64>,
        #[serde(default)]
        query: String,
        tz: Option<String>,
        worker: Option<String>,
        before: Option<Cursor>,
        after_revision: Option<u64>,
    },
    Hit {
        run: String,
        revision: u64,
        tz: Option<String>,
    },
    Event {
        run: String,
        revision: u64,
        tz: Option<String>,
    },
    File {
        run: String,
        path: String,
    },
    Tools {
        run: String,
        revisions: Option<Vec<u64>>,
        range: Option<Range>,
        before: Option<Cursor>,
        tz: Option<String>,
    },
    Usage {
        agent: String,
    },
    AssistantReply {
        agent: WebAgentRef,
        run: String,
        filter: history::ReplyFilter,
    },
    Prompts {
        #[serde(default)]
        query: String,
    },
    PromptText {
        id: i64,
    },
    AnswerQuestion {
        agent: WebAgentRef,
        run: String,
        submission: yinz_process::questions::PromptSubmission,
    },
    SubmissionStatus {
        agent: WebAgentRef,
        submission_id: String,
    },
    DiscardSubmission {
        agent: WebAgentRef,
        submission_id: String,
    },
    Prompt {
        agent: WebAgentRef,
        submission_id: String,
        text: String,
    },
    Focus {
        agent: WebAgentRef,
    },
    Terminal {
        agent: WebAgentRef,
        after: Option<String>,
    },
    /// A terminal read that also admits the native terminal socket: the listener
    /// opens a stream only when the web plugin answers this operation successfully.
    TerminalStream {
        agent: WebAgentRef,
        after: Option<String>,
    },
    TerminalInput {
        agent: WebAgentRef,
        data: WebTerminalInput,
    },
    Screen {
        agent: WebAgentRef,
        #[serde(default = "screen_lines")]
        lines: usize,
    },
    Keys {
        agent: WebAgentRef,
        keys: Vec<String>,
    },
}
#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
enum Checkout {
    Existing { path: std::path::PathBuf },
    New { branch: String },
}

fn screen_lines() -> usize {
    80
}

#[derive(Debug)]
struct Error {
    code: &'static str,
    message: String,
}
type Result<T> = std::result::Result<T, Error>;
fn error(code: &'static str, message: impl Into<String>) -> Error {
    Error {
        code,
        message: message.into(),
    }
}
/// The session's socket dir, or the error a web request reports without one.
fn socket_dir(senders: &ThreadSenders) -> Result<std::path::PathBuf> {
    senders
        .context()
        .map(|context| context.paths.socket_dir().to_path_buf())
        .map_err(|e| error("unavailable", format!("{e:#}")))
}

fn invalid(message: impl Into<String>) -> Error {
    error("invalid", message)
}
fn identifier(value: &str) -> Result<()> {
    if valid_web_identity(value) {
        Ok(())
    } else {
        Err(invalid(
            "identity must be nonblank and contain no control characters",
        ))
    }
}
fn revision(value: u64, zero: bool) -> Result<()> {
    // Leave room for the archive's next-revision watermark and signed SQLite predicates.
    if value < i64::MAX as u64 && (zero || value > 0) {
        Ok(())
    } else {
        Err(invalid("revision must fit the signed archive cursor range"))
    }
}
fn cursor(value: &Cursor) -> Result<()> {
    revision(value.revision, false)?;
    if value
        .created_at_ms
        .is_some_and(|at| !(-377705116800000..=253402300799999).contains(&at))
    {
        return Err(invalid("cursor timestamp is out of range"));
    }
    Ok(())
}
fn range(value: &Range) -> Result<()> {
    if let Some(start) = &value.start {
        cursor(start)?;
    }
    if let Some(end) = &value.end {
        cursor(end)?;
    }
    if value
        .start
        .zip(value.end)
        .is_some_and(|(start, end)| start >= end)
    {
        return Err(invalid("range endpoints must be ordered"));
    }
    if let Some(worker) = &value.worker {
        identifier(worker)?;
    }
    Ok(())
}
fn agent_ref(agent: &WebAgentRef) -> Result<()> {
    for value in [&agent.id, &agent.kind, &agent.session_id] {
        identifier(value)?;
    }
    Ok(())
}
impl Operation {
    fn parse(input: &str) -> Result<Self> {
        Self::parse_with(input, |error| invalid(error.to_string()))
    }

    fn parse_with(
        input: &str,
        invalid_json: impl FnOnce(serde_json::Error) -> Error,
    ) -> Result<Self> {
        if input.len() > 64 * 1024 {
            return Err(invalid("request exceeds 64 KiB"));
        }
        let op: Self = serde_json::from_str(input).map_err(invalid_json)?;
        if let Self::List {
            pane_annotation_keys,
        }
        | Self::History {
            pane_annotation_keys,
            ..
        } = &op
        {
            validate_annotation_keys(pane_annotation_keys)?;
        }
        match &op {
            Self::History {
                agent,
                run,
                from,
                query,
                worker,
                before,
                after_revision,
                ..
            } => {
                identifier(run)?;
                if let Some(agent) = agent {
                    identifier(agent)?;
                }
                if let Some(worker) = worker {
                    identifier(worker)?;
                }
                if let Some(from) = from {
                    revision(*from, true)?;
                }
                if let Some(after) = after_revision {
                    revision(*after, true)?;
                }
                if let Some(before) = before {
                    cursor(before)?;
                }
                if (before.is_some() && after_revision.is_some())
                    || (from.is_some()
                        && (before.is_some() || after_revision.is_some() || worker.is_some()))
                    || (!query.is_empty()
                        && (before.is_some() || after_revision.is_some() || worker.is_some()))
                {
                    return Err(invalid(
                        "search, chronological and delivery cursors are mutually exclusive",
                    ));
                }
            },
            Self::Hit {
                run, revision: rev, ..
            }
            | Self::Event {
                run, revision: rev, ..
            } => {
                identifier(run)?;
                revision(*rev, false)?;
            },
            Self::File { run, path } => {
                identifier(run)?;
                if path.trim().is_empty() || path.len() > 4096 || path.chars().any(char::is_control)
                {
                    return Err(invalid("Invalid file path."));
                }
            },
            Self::Tools {
                run,
                revisions,
                range: scope,
                before,
                ..
            } => {
                identifier(run)?;
                match (revisions, scope) {
                    (Some(revisions), None)
                        if !revisions.is_empty() && revisions.len() <= 30 && before.is_none() =>
                    {
                        for rev in revisions {
                            revision(*rev, false)?;
                        }
                    },
                    (None, Some(scope)) => {
                        range(scope)?;
                        if let Some(before) = before {
                            cursor(before)?;
                        }
                    },
                    _ => return Err(invalid(
                        "tools requires either 1 to 30 revisions or a range with optional before",
                    )),
                }
            },
            Self::AssistantReply { agent, run, filter } => {
                agent_ref(agent)?;
                identifier(run)?;
                if filter.query.as_ref().is_some_and(|q| q.len() > 1024) {
                    return Err(invalid("Search text too long"));
                }
            },
            Self::Usage { agent } => identifier(agent)?,
            Self::LaunchChoices { project } => {
                if let Some(project) = project {
                    identifier(project)?;
                }
            },
            Self::Launch(WebLaunch {
                submission_id,
                kind,
                project,
                checkout,
                ..
            }) => {
                yinz_types::agent::control::validate_submission_id(submission_id)
                    .map_err(invalid)?;
                identifier(project)?;
                identifier(kind)?;
                match checkout {
                    Checkout::Existing { path } if !path.is_absolute() => {
                        return Err(invalid("Choose an absolute checkout path"))
                    },
                    Checkout::New { branch } => identifier(branch)?,
                    _ => {},
                }
            },
            Self::Fork {
                kind,
                agent,
                submission_id,
            } => {
                identifier(kind)?;
                agent_ref(agent)?;
                yinz_types::agent::control::validate_submission_id(submission_id)
                    .map_err(invalid)?;
            },
            Self::Dupe {
                agent,
                submission_id,
            }
            | Self::LaunchStatus {
                submission_id,
                agent,
            } => {
                yinz_types::agent::control::validate_submission_id(submission_id)
                    .map_err(invalid)?;
                agent_ref(agent)?;
            },
            Self::Move { agent, destination } => {
                agent_ref(agent)?;
                let names = match destination {
                    MoveDestination::NewTab { name, .. } => [name.as_ref(), None],
                    MoveDestination::NewGroup { name, tab_name } => {
                        [name.as_ref(), tab_name.as_ref()]
                    },
                    MoveDestination::Tab { incarnation, .. } => {
                        identifier(incarnation)?;
                        [None, None]
                    },
                };
                for name in names.into_iter().flatten() {
                    if name.len() > 512 || name.chars().any(char::is_control) {
                        return Err(invalid("Invalid destination name"));
                    }
                }
            },
            Self::Destinations { agent } | Self::Close { agent } | Self::Focus { agent } => {
                agent_ref(agent)?
            },
            Self::AnswerQuestion { agent, run, .. } => {
                agent_ref(agent)?;
                identifier(run)?;
            },
            Self::SubmissionStatus {
                agent,
                submission_id,
            } => {
                agent_ref(agent)?;
                WebAgentAction::SubmissionStatus {
                    submission_id: submission_id.clone(),
                }
                .validate()
                .map_err(invalid)?;
            },
            Self::DiscardSubmission {
                agent,
                submission_id,
            } => {
                agent_ref(agent)?;
                WebAgentAction::DiscardUnconfirmed {
                    submission_id: submission_id.clone(),
                }
                .validate()
                .map_err(invalid)?;
            },
            Self::Prompt {
                agent,
                submission_id,
                text,
            } => {
                agent_ref(agent)?;
                WebAgentAction::Prompt {
                    text: text.clone(),
                    submission_id: submission_id.clone(),
                }
                .validate()
                .map_err(invalid)?;
            },
            Self::Terminal { agent, after } | Self::TerminalStream { agent, after } => {
                agent_ref(agent)?;
                WebAgentAction::Terminal {
                    after: after.clone(),
                }
                .validate()
                .map_err(invalid)?;
            },
            Self::TerminalInput { agent, data } => {
                agent_ref(agent)?;
                WebAgentAction::TerminalInput { data: data.clone() }
                    .validate()
                    .map_err(invalid)?;
            },
            Self::Screen { agent, lines } => {
                agent_ref(agent)?;
                WebAgentAction::Read { lines: *lines }
                    .validate()
                    .map_err(invalid)?;
            },
            Self::Keys { agent, keys } => {
                agent_ref(agent)?;
                WebAgentAction::SendKeys { keys: keys.clone() }
                    .validate()
                    .map_err(invalid)?;
            },
            Self::Prompts { query } => {
                if query.len() > 1024 {
                    return Err(invalid("Search text too long"));
                }
            },
            Self::List { .. } | Self::PromptText { .. } => {},
        }
        Ok(op)
    }
}

pub(crate) fn handle(
    call: &AgentViewCall,
    web: &crate::web_host::WebHost,
    senders: &ThreadSenders,
    data: &DataAccess,
) -> Value {
    match Operation::parse(&call.request).and_then(|op| execute(op, call, web, senders, data)) {
        Ok(value) => json!({"ok":value}),
        Err(e) => json!({"error":{"code":e.code,"message":e.message}}),
    }
}
fn snapshot(senders: &ThreadSenders) -> Result<Vec<WebLiveAgent>> {
    let (reply, rx) = crossbeam::channel::bounded(1);
    senders
        .send_to_screen(ScreenInstruction::WebLiveAgents { reply })
        .map_err(|e| error("failed", format!("Cannot request live agents: {e}")))?;
    rx.recv_timeout(Duration::from_secs(5))
        .map_err(|_| error("unavailable", "Live agent snapshot unavailable"))
}

// Web clients also browse detached sessions, where no open desktop palette
// is refreshing the peer cache. Share one scan across concurrent phone polls.
fn refresh_web_peers(senders: &ThreadSenders) {
    let Some(state) = yinz_bus::background_jobs::session_scan_state() else {
        return;
    };
    let Ok(context) = senders.context() else {
        return;
    };
    let Ok(mut last) = state.last_web_peer_scan.try_lock() else {
        return;
    };
    if last.is_none_or(|when| when.elapsed() >= Duration::from_secs(2)) {
        if let Err(error) = super::sessions::scan_session_list(&context.paths, senders) {
            log::warn!("Cannot refresh peer agents: {error:#}");
        }
        *last = Some(Instant::now());
    }
}
fn labels(
    sources: Vec<palette::AgentLabelSource>,
    data: &DataAccess,
) -> Result<BTreeMap<String, palette::AgentLabels>> {
    // A card opens the main conversation. Worker replies belong to separate timelines.
    palette_agents::compute_labels(sources, data, true).map_err(|e| error("failed", e))
}
fn row(live: &WebLiveAgent, label: Option<&palette::AgentLabels>) -> Value {
    let agent = live.pane.process.agent.as_ref();
    let kind = agent.map(|a| a.kind.as_str()).unwrap_or_default();
    let session_id = agent
        .and_then(|a| a.session_id.as_deref())
        .unwrap_or_default();
    let detail_id = live.peer_detail_id();
    let identity = WebAgentRef {
        id: if live.current_session {
            live.id.clone()
        } else {
            detail_id.clone().unwrap_or_default()
        },
        kind: kind.into(),
        session_id: session_id.into(),
    };
    let mut row = json!({"id":live.id,"ref":identity,"session":live.session,"current_session":live.current_session,
        "pane_id":live.pane.id.to_string(),"pane":live.pane_label,"provider":live.provider,
        "model":live.pane.process.agent_settings.model,"effort":live.pane.process.agent_settings.effort,
        "state":live.metadata.get("state"),"glyph":live.glyph,"status":live.status,"host":live.host,
        "title":live.pane.title,"activity":live.activity,"project":label.map(|l| l.project.as_str()).unwrap_or_default(),
        "branch":label.map(|l| l.branch.as_str()).unwrap_or_default(),"last_reply":label.and_then(|l| l.last_reply.as_ref())
            .map(|r| json!({"revision":r.revision,"text":r.text,"truncated":r.truncated})),
        "last_prompt_at_ms":label.and_then(|l| l.last_prompt_at_ms),
        "waiting_for_answer":palette::waiting_for_answer(&live.pane),
        "last_hook_at_ms":live.pane.process.last_hook_at_ms,"focused":live.focused,"selectable":live.selectable,
        "suppressed":live.suppressed,"directory":live.metadata.get("directory"),"run":live.run,
        "wait_needs_a_person":agent.is_some_and(|a| a.wait_needs_a_person),"source":live.metadata.get("source"),
        "can_prompt":live.matches(&identity),
        "prompt_unavailable":if !live.current_session && detail_id.is_none() {
            Some("Live controls are unavailable until the peer publishes its identity. Refresh Agents and reopen the card.")
        } else if !valid_web_identity(session_id) {
            Some("Agent has no conversation ID")
        } else {
            None
        },
        "usage_unavailable":live.usage_unavailable});
    if let Some(root) = live.pane.process.target.bubblewrap_root() {
        row["bubblewrap"] = json!(root.to_string_lossy());
    }
    if let Some(tab) = &live.local_tab {
        row["location"] = json!({"group":live.tab_group,"tab":{"id":tab.id,"name":tab.name}});
    }
    if let Some(id) = detail_id {
        row["detail_id"] = json!(id);
    }
    row
}

const ANNOTATION_VALUE_BYTES: usize = 4096;
const ANNOTATION_ROW_BYTES: usize = 8192;
const ANNOTATION_RESPONSE_BYTES: usize = 65536;

pub(crate) fn valid_annotation_key(key: &str) -> bool {
    key.len() <= 128
        && key.contains('.')
        && key.split('.').all(|segment| {
            !segment.is_empty()
                && segment
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        })
}

fn validate_annotation_keys(keys: &[String]) -> Result<()> {
    if keys.len() > 8
        || keys
            .iter()
            .enumerate()
            .any(|(offset, key)| !valid_annotation_key(key) || keys[..offset].contains(key))
    {
        return Err(invalid("invalid pane annotation selectors"));
    }
    Ok(())
}

fn project_annotations(
    row: &mut Value,
    live: &WebLiveAgent,
    keys: &[String],
    remaining: &mut usize,
) {
    let mut selected = serde_json::Map::new();
    let mut object_bytes = 2; // {}
    for key in keys {
        let Some(value) = live.pane.metadata.get(key) else {
            continue;
        };
        if !yinz_types::data::pane_metadata_value_fits_depth(value) {
            continue;
        }
        // A fixed-size writer bounds serialization even for unchecked peer values.
        let mut scratch = [0u8; ANNOTATION_VALUE_BYTES];
        let mut writer = io::Cursor::new(scratch.as_mut_slice());
        if serde_json::to_writer(&mut writer, value).is_err() {
            continue;
        }
        // Selector grammar excludes characters that require JSON escaping.
        let entry = key.len() + 3 + writer.position() as usize + usize::from(!selected.is_empty());
        let cost = entry
            + if selected.is_empty() {
                r#","pane_annotations":{}"#.len()
            } else {
                0
            };
        if object_bytes + entry <= ANNOTATION_ROW_BYTES && cost <= *remaining {
            selected.insert(key.clone(), value.clone());
            object_bytes += entry;
            *remaining -= cost;
        }
    }
    if !selected.is_empty() {
        row["pane_annotations"] = Value::Object(selected);
    }
}

fn display_field(annotation: &Value, name: &str) -> Option<String> {
    let value = annotation.get(name)?;
    if let Some(n) = value.as_u64() {
        return Some(n.to_string());
    }
    let text = value.as_str()?;
    (text.len() <= 128
        && crate::web_host::nonblank_label(text)
        && !text.chars().any(char::is_control))
    .then(|| text.to_owned())
}

fn card_display(card: &WebAgentCard, registration: &str, annotation: &Value) -> Option<Value> {
    let field = |name: &str| display_field(annotation, name);
    let mut text = String::new();
    for part in &card.label {
        text.push_str(&part.prefix);
        text.push_str(&field(&part.field)?);
    }
    if text.len() > 128 {
        return None;
    }
    let mut display = json!({
        "id":card.id, "section":card.section, "registration":registration,
        "text":text, "badge":card.badge
    });
    if let Some(link) = &card.link {
        let id = field(&link.field)?;
        if !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
        {
            return None;
        }
        display["path"] = json!(format!("{}/{id}", link.page));
    }
    Some(display)
}

// Join the list's card to the verified history page without exposing the private
// action revision. Changes to unrelated fields (e.g. status) keep the same view.
fn inspector_version(card: &PublishedCard, row: &Value, display: &Value) -> String {
    use sha2::{Digest, Sha256};
    let mut hash = Sha256::new();
    hash.update(card.revision.as_bytes());
    hash.update(json!([card.registration, row["ref"], row["run"], display["path"]]).to_string());
    hash.finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn map_agent_cards(row: &mut Value, cards: &[PublishedCard], remaining: &mut usize) {
    // Remove the entire selection before returning to the builtin, even on invalid input.
    let Some(annotations) = row
        .as_object_mut()
        .and_then(|fields| fields.remove("pane_annotations"))
    else {
        return;
    };
    let mut displays = Vec::new();
    for published in cards {
        let PublishedCard {
            mapping: card,
            registration,
            ..
        } = published;
        let Some(mut display) = annotations
            .get(&card.key)
            .and_then(|a| card_display(card, registration, a))
        else {
            continue;
        };
        if row["can_prompt"] == true
            && let Some(action) = &card.action
        {
            display["action"] =
                section_action::offer(published, &row["ref"], Value::Null, &display, &action.label);
        }
        if row["can_prompt"] == true
            && let Some(label) = &card.inspector_label
            && annotations[&card.key]["run"] == row["run"]
        {
            display["inspector"] = json!({
                "publisher":published.plugin.get(), "label":label,
                "version":inspector_version(published, row, &display)
            });
        }
        let cost = display.to_string().len()
            + if displays.is_empty() {
                r#","plugin_cards":[]"#.len()
            } else {
                1
            };
        if cost <= *remaining {
            displays.push(display);
            *remaining -= cost;
        }
    }
    if !displays.is_empty() {
        row["plugin_cards"] = Value::Array(displays);
    }
}

// Delivery may repeat a tail event. Only identical repetitions name one event.
fn timeline_revisions(page: &Value) -> HashSet<u64> {
    let mut seen = BTreeMap::new();
    let mut eligible = HashSet::new();
    for event in page["events"].as_array().into_iter().flatten() {
        let Some(rev @ 1..=9_007_199_254_740_991) = event["revision"].as_u64() else {
            continue;
        };
        if let Some(previous) = seen.insert(rev, event) {
            if previous != event {
                eligible.remove(&rev);
            }
        } else if event["range"].is_null()
            && !matches!(
                event["kind"].as_str(),
                None | Some("tools" | "tool_call" | "tool_result")
            )
            && event["revisions"] == json!([rev])
            && event["request"]["op"] == "event"
            && event["request"]["run"] == page["run"]
            && event["request"]["revision"] == rev
        {
            eligible.insert(rev);
        }
    }
    for rev in page["suppressed_result_revisions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_u64)
    {
        eligible.remove(&rev);
    }
    eligible
}

fn timeline_notes(
    annotation: &Value,
    field: &str,
    eligible: &HashSet<u64>,
    revision_key: uuid::Uuid,
) -> Option<Value> {
    use sha2::{Digest, Sha256};
    let events = annotation["events"].as_array()?;
    if events.len() > 16 {
        return None;
    }
    let mut notes = BTreeMap::new();
    for event in events {
        if let Some(rev @ 1..=9_007_199_254_740_991) = event["revision"].as_u64() {
            notes
                .entry(rev)
                .and_modify(|note| *note = None)
                .or_insert_with(|| display_field(event, field));
        }
    }
    // Only send labels for this page. A tail poll can renew an unchanged label
    // on an earlier page even when a different label is added or removed.
    let mut versions = Vec::new();
    let mut events = Vec::new();
    for (revision, text) in notes {
        let Some(text) = text else { continue };
        let hash = Sha256::digest(
            json!([revision, text, revision_key.simple().to_string()])
                .to_string()
                .as_bytes(),
        );
        let version: String = hash[..16]
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        if eligible.contains(&revision) {
            events.push(json!({"revision":revision,"text":text,"version":version}));
        }
        versions.push(version);
    }
    (!versions.is_empty()).then(|| json!({"versions":versions,"events":events}))
}

fn map_timeline(
    page: &mut Value,
    live: &WebLiveAgent,
    recorded: &palette::RecordedConversation,
    cards: &[PublishedCard],
) {
    // A new conversation can inherit the previous run ID until the recorder
    // rebinds it. Verify against the page's original header, before live overlays.
    let Some(source) = live.label_source.run.as_ref() else {
        return;
    };
    let run = recorded.run.as_str();
    if live.run.as_deref() != Some(run)
        || source.id != run
        || page["run"] != run
        || recorded.host_id.is_empty()
        || recorded.host_id != source.host_id
        || recorded.session != source.session
        || page["live"]["can_prompt"] != true
        || page["live"]["ref"]["kind"] != recorded.kind
        || page["live"]["ref"]["session_id"] != recorded.session_id
    {
        return;
    }
    let mut keys = Vec::new();
    for PublishedCard { mapping: card, .. } in cards {
        if (card.timeline.is_some() || card.inspector_label.is_some()) && !keys.contains(&card.key)
        {
            keys.push(card.key.clone());
        }
    }
    if keys.is_empty() {
        return;
    }
    let mut selection = json!({});
    let mut remaining = ANNOTATION_RESPONSE_BYTES;
    project_annotations(&mut selection, live, &keys, &mut remaining);
    let eligible = timeline_revisions(page);
    let mut links = Vec::new();
    let mut inspectors = Vec::new();
    let mut notes = Vec::new();
    for published in cards {
        let PublishedCard {
            mapping: card,
            registration,
            ..
        } = published;
        let annotation = &selection["pane_annotations"][&card.key];
        if annotation["run"] != run {
            continue;
        }
        let link = card_display(card, registration, annotation);
        if card.inspector_label.is_some()
            && let Some(link) = &link
        {
            inspectors.push(inspector_version(published, &page["live"], link));
        }
        let Some(timeline) = &card.timeline else {
            continue;
        };
        if timeline.run_link
            && let Some(link) = link
        {
            links.push(link);
        }
        if let Some(field) = &timeline.event_field
            && let Some(mut group) =
                timeline_notes(annotation, field, &eligible, published.revision)
        {
            if let Some(action) = &timeline.action {
                for note in group["events"].as_array_mut().into_iter().flatten() {
                    let Some(event) = page["events"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .find(|e| e["revision"] == note["revision"])
                    else {
                        continue;
                    };
                    if !action.assistant_reply
                        || matches!(event["kind"].as_str(), Some("message" | "result"))
                    {
                        let target =
                            json!({"run":run,"revision":note["revision"],"kind":event["kind"]});
                        note["action"] = section_action::offer(
                            published,
                            &page["live"]["ref"],
                            target,
                            note,
                            &action.label,
                        );
                    }
                }
            }
            group["id"] = json!(card.id);
            group["section"] = json!(card.section);
            group["registration"] = json!(registration);
            group["badge"] = json!(card.badge);
            notes.push(group);
        }
    }
    if !links.is_empty() || !notes.is_empty() || !inspectors.is_empty() {
        let mut display = json!({"run":run,"links":links,"notes":notes});
        if !inspectors.is_empty() {
            display["inspectors"] = json!(inspectors);
        }
        if display.to_string().len() + r#","plugin_timeline":"#.len() <= ANNOTATION_RESPONSE_BYTES {
            page["plugin_timeline"] = display;
        }
    }
}

fn unique_live<T>(mut matches: impl Iterator<Item = T>) -> Option<T> {
    let first = matches.next()?;
    matches.next().is_none().then_some(first)
}

fn detail_target(mut live: Vec<WebLiveAgent>, id: &str) -> Option<WebLiveAgent> {
    let scoped = id.starts_with(PEER_DETAIL_PREFIX);
    let index = unique_live(live.iter().enumerate().filter_map(|(index, row)| {
        let matched = if scoped {
            row.peer_detail_id().as_deref() == Some(id)
        } else {
            row.current_session && row.id == id
        };
        matched.then_some(index)
    }))?;
    Some(live.swap_remove(index))
}

fn target(senders: &ThreadSenders, agent: &WebAgentRef) -> Result<WebLiveAgent> {
    unique_live(snapshot(senders)?.into_iter().filter(|a| a.matches(agent)))
        .ok_or_else(|| error("target_changed", "Agent disappeared or changed identity"))
}

fn verify_peer(
    sockets: &std::path::Path,
    live: &WebLiveAgent,
    agent: &WebAgentRef,
    action: WebAgentAction,
    deadline: Instant,
) -> Result<()> {
    let unavailable = || {
        error(
            "unavailable",
            "Peer Focus is unavailable. Refresh Agents and try again.",
        )
    };
    if live.tab_group_session != live.session {
        return Err(error(
            "unavailable",
            "Focus is temporarily unavailable while the peer publishes its renamed session. Refresh Agents and reopen the card.",
        ));
    }
    let expected_instance = live
        .peer_instance
        .clone()
        .ok_or_else(|| error("target_changed", "Peer identity unavailable"))?;
    let request = AgentRequest::WebPeerGuarded {
        expected_instance,
        pane_id: live.pane.id,
        expected_kind: agent.kind.clone(),
        expected_session_id: agent.session_id.clone(),
        action,
    };
    let response =
        palette_agents::control_peer(sockets, &live.tab_group_session, request, deadline)
            .map_err(|_| unavailable())?;
    match response.outcome {
        AgentOutcome::Ok if Instant::now() < deadline => Ok(()),
        AgentOutcome::TargetChanged => Err(error(
            "target_changed",
            "Agent disappeared or changed identity",
        )),
        _ => Err(unavailable()),
    }
}

fn control(
    agent: WebAgentRef,
    action: WebAgentAction,
    client: ClientId,
    senders: &ThreadSenders,
    data: &DataAccess,
) -> Result<Value> {
    let live = target(senders, &agent)?;
    let response = control_response(&live, &agent, action, client, senders, data)?;
    Ok(json!({"response":response}))
}

/// Why a native terminal stream could not open: the API error code and message.
#[derive(Debug)]
pub struct WebTerminalRefusal {
    pub code: &'static str,
    pub message: String,
}

/// A browser's native terminal stream over one live agent, local or in a peer session.
/// The target is resolved once; the owning screen still checks the agent's identity on
/// every read and write, so a replaced agent answers `TargetChanged`.
pub struct WebTerminal {
    live: WebLiveAgent,
    agent: WebAgentRef,
    senders: ThreadSenders,
    data: Arc<DataAccess>,
}

impl WebTerminal {
    /// Resolves `agent`, the browser's `{id, kind, session_id}`. Blocks on the screen.
    pub fn open(
        agent: Value,
        senders: ThreadSenders,
        data: Arc<DataAccess>,
    ) -> std::result::Result<Self, WebTerminalRefusal> {
        let refuse = |e: Error| WebTerminalRefusal {
            code: e.code,
            message: e.message,
        };
        let agent: WebAgentRef =
            serde_json::from_value(agent).map_err(|e| refuse(invalid(e.to_string())))?;
        agent_ref(&agent).map_err(refuse)?;
        let live = target(&senders, &agent).map_err(refuse)?;
        Ok(Self {
            live,
            agent,
            senders,
            data,
        })
    }

    pub fn read(&self, after: Option<String>, wait_ms: u32) -> AgentResponse {
        self.control(WebAgentAction::TerminalWait { after, wait_ms })
    }

    pub fn input(&self, data: WebTerminalInput) -> AgentResponse {
        self.control(WebAgentAction::TerminalInput { data })
    }

    fn control(&self, action: WebAgentAction) -> AgentResponse {
        // Terminal reads and writes never launch, so they need no acting client.
        control_response(
            &self.live,
            &self.agent,
            action,
            ClientId::NONE,
            &self.senders,
            &self.data,
        )
        .unwrap_or_else(|e| {
            let mut response = AgentResponse::new(if e.code == "target_changed" {
                AgentOutcome::TargetChanged
            } else {
                AgentOutcome::Failed
            });
            response.message = Some(e.message);
            response
        })
    }
}

fn control_response(
    live: &WebLiveAgent,
    agent: &WebAgentRef,
    action: WebAgentAction,
    client: ClientId,
    senders: &ThreadSenders,
    data: &DataAccess,
) -> Result<AgentResponse> {
    let lookup = matches!(action, WebAgentAction::SubmissionStatus { .. });
    let submission_id = action.submission_id().map(str::to_owned);
    let mut response = if live.current_session {
        let request = AgentRequest::WebGuarded {
            pane_id: live.pane.id,
            expected_kind: agent.kind.clone(),
            expected_session_id: agent.session_id.clone(),
            action,
        };
        agent_control::control_agent(request, client, senders, data)
    } else {
        let expected_instance = live
            .peer_instance
            .clone()
            .ok_or_else(|| error("target_changed", "Peer identity unavailable"))?;
        let deadline = Instant::now() + agent_control::web_control_timeout(&action);
        let request = AgentRequest::WebPeerGuarded {
            expected_instance,
            pane_id: live.pane.id,
            expected_kind: agent.kind.clone(),
            expected_session_id: agent.session_id.clone(),
            action,
        };
        // Only a session obtained from this fresh snapshot can become a route.
        palette_agents::control_peer(
            &socket_dir(senders)?,
            &live.tab_group_session,
            request,
            deadline,
        )
        .unwrap_or_else(|message| {
            let mut response = AgentResponse::new(AgentOutcome::Failed);
            response.message = Some(message);
            response.submission_id = submission_id;
            response
        })
    };
    // The owning screen stamps every reply. A host or IPC failure has no receipt.
    if lookup && response.server_instance.is_none() {
        return Err(error(
            "unavailable",
            "The owning session did not answer the submission lookup.",
        ));
    }
    if let Some(output) = &mut response.output {
        output.retain(|ch| !ch.is_control() || matches!(ch, '\n' | '\t'));
    }
    Ok(response)
}

fn question(
    live: &WebLiveAgent,
    agent: &WebAgentRef,
    run: String,
    submission: Option<yinz_process::questions::PromptSubmission>,
    client: ClientId,
    senders: &ThreadSenders,
    data: &DataAccess,
) -> Result<Value> {
    let guard = control_response(
        live,
        agent,
        WebAgentAction::QuestionOwner { run },
        client,
        senders,
        data,
    )?;
    if guard.outcome == AgentOutcome::TargetChanged {
        return Err(error("target_changed", "Agent or run changed"));
    }
    let reference = guard
        .output
        .filter(|_| guard.outcome == AgentOutcome::Ok)
        .ok_or_else(|| error("unavailable", "Prompt owner is unavailable."))?;
    let result = yinz_process::questions::request_prompt(
        &socket_dir(senders)?,
        &reference,
        &agent.kind,
        &agent.session_id,
        submission,
    )
    .map_err(|_| {
        error(
            "unavailable",
            "Prompt response unavailable. Refresh to check its status.",
        )
    })?;
    if result["invalid"] == true {
        return Err(invalid("Choose a valid response for the open prompt."));
    }
    if let Some(message) = result["error"].as_str() {
        return Err(error("question_closed", message));
    }
    Ok(result)
}

fn read(
    action: HistoryAction,
    tz: Option<&str>,
    client: ClientId,
    senders: &ThreadSenders,
    data: &DataAccess,
) -> Result<HistoryReply> {
    let request = palette::AgentRequest {
        timezone: yinz_runtime::client_time::ClientTimeZone::from_client(tz),
        client,
        opening: 0,
        step: 0,
        source: Default::default(),
        terminal_source: None,
        action: AgentAction::History(action),
        values: vec![],
        active: Arc::new(AtomicBool::new(true)),
    };
    match palette_agents::execute(&request, senders, data).map_err(|e| error("failed", e))? {
        AgentReply::History(reply) => Ok(reply),
        _ => Err(error("failed", "Unexpected native history reply")),
    }
}
fn event(data: &DataAccess, run: &str, rev: u64) -> Result<HistoryReply> {
    history::read_event(data, run, rev).map_err(|e| match e {
        history::RetainedEventError::NotFound => error("not_found", e.to_string()),
        history::RetainedEventError::Failed(message) => error("failed", message),
    })
}

// Compatibility groups include both fields twice, as JSON and rendered HTML.
// Even sixfold escaping of both copies fits 4 MiB with room for the reader
// markup, separators and clipping notices. Share each field among all revisions.
const GROUP_FIELD_BYTES: usize = 160 * 1024;

fn group_preview(mut text: String, limit: usize) -> String {
    if text.len() > limit {
        text.truncate(text.floor_char_boundary(limit));
        text.push_str("\n[incomplete tool preview]");
    }
    text
}

/// How many past prompts the web app's picker offers at once. Its filter searches all of them.
const WEB_PROMPTS: usize = 100;

/// The past prompts as a response body. Most are agents' instructions of several pages, which
/// would make a list of a megabyte for a phone to load at every pause in typing. So a longer one
/// is only a `preview` around its first match, and its `text` is a request of its own.
fn prompts_body(mut prompts: Vec<(i64, PromptRecord)>, query: &str) -> Value {
    let more = prompts.len() > WEB_PROMPTS;
    prompts.truncate(WEB_PROMPTS);
    let prompts: Vec<_> = prompts
        .into_iter()
        .map(|(id, p)| {
            if p.text.chars().nth(SNIPPET_CHARS).is_none() {
                json!({"id":id,"text":p.text,"description":p.description})
            } else {
                json!({"id":id,"preview":snippet(&p.text, query),"description":p.description})
            }
        })
        .collect();
    json!({"prompts":prompts,"more":more})
}

const MAX_FILE_PREVIEW_BYTES: usize = 256 * 1024;

fn preview_path_alias(path: &Path) -> Cow<'_, Path> {
    if cfg!(target_os = "macos") {
        // Only these system aliases are trusted. Leave every remaining component
        // for the descriptor-relative walk to check.
        for (alias, target) in [("/tmp", "/private/tmp"), ("/var", "/private/var")] {
            if let Ok(suffix) = path.strip_prefix(alias) {
                return Cow::Owned(Path::new(target).join(suffix));
            }
        }
    }
    Cow::Borrowed(path)
}

fn file_preview(cwd: &Path, path: &Path) -> Result<Value> {
    let missing = || {
        error(
            "not_found",
            "Could not open the file in this run’s working directory.",
        )
    };
    let root = preview_path_alias(cwd);
    let path = preview_path_alias(path);
    let relative = if path.is_absolute() {
        path.strip_prefix(&root).map_err(|_| missing())?
    } else {
        path.strip_prefix(".").unwrap_or(&path)
    };
    let filesystem = Path::new("/");
    let root_path = root.strip_prefix(filesystem).map_err(|_| missing())?;
    if root_path.as_os_str().is_empty() {
        return Err(missing());
    }
    let directory = open_root(filesystem)
        .and_then(|filesystem| open_beneath(&filesystem, root_path))
        .map_err(|_| missing())?;
    if !directory.metadata().map_err(|_| missing())?.is_dir() {
        return Err(missing());
    }
    let file = open_beneath(&directory, relative).map_err(|_| missing())?;
    if !file.metadata().map_err(|_| missing())?.is_file() {
        return Err(missing());
    }
    let mut bytes = Vec::new();
    file.take((MAX_FILE_PREVIEW_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|_| missing())?;
    let truncated = bytes.len() > MAX_FILE_PREVIEW_BYTES;
    bytes.truncate(MAX_FILE_PREVIEW_BYTES);
    let unsupported = || invalid("This file cannot be previewed as UTF-8 text.");
    if bytes.contains(&0) {
        return Err(unsupported());
    }
    let text = match std::str::from_utf8(&bytes) {
        Ok(text) => text,
        Err(e) if truncated && e.error_len().is_none() => {
            std::str::from_utf8(&bytes[..e.valid_up_to()]).map_err(|_| unsupported())?
        },
        Err(_) => return Err(unsupported()),
    };
    Ok(json!({"text": text, "truncated": truncated}))
}

fn run_file(senders: &ThreadSenders, data: &DataAccess, run: &str, path: &str) -> Result<Value> {
    let context = senders
        .context()
        .map_err(|_| error("unavailable", "This server cannot resolve the run’s files."))?;
    let missing = || error("not_found", "This run has no local working directory.");
    let header = history::retained_run_header(data, run)
        .map_err(|_| error("failed", "Could not read the run’s working directory."))?
        .ok_or_else(missing)?;
    let cwd = Path::new(header.cwd.as_deref().ok_or_else(missing)?);
    if header.host.as_deref().is_some_and(|host| !host.is_empty())
        || (!header.host_id.as_str().is_empty() && &header.host_id != context.host_id())
    {
        return Err(missing());
    }
    if let Some(checkout) = header.bubblewrap.as_deref() {
        let checkout = Path::new(checkout);
        // The recorded checkout is mounted at the same path inside the sandbox.
        // Other paths can name different files in the run and on the host.
        if !checkout.is_absolute() || checkout == Path::new("/") || !cwd.starts_with(checkout) {
            return Err(missing());
        }
    }
    file_preview(cwd, Path::new(path))
}

/// Navigation is a closed adapter, never serialized native actions (in particular Resume).
fn navigation(action: &HistoryAction) -> Option<Value> {
    Some(match action {
        HistoryAction::Run { id, from, query } => {
            json!({"op":"history","run":id,"from":from,"query":query})
        },
        HistoryAction::Conversation {
            id,
            worker,
            before,
            after_revision,
        } => {
            json!({"op":"history","run":id,"worker":worker,"before":before,"after_revision":after_revision})
        },
        HistoryAction::Hit { id, revision } => json!({"op":"hit","run":id,"revision":revision}),
        HistoryAction::Event { id, revision } => json!({"op":"event","run":id,"revision":revision}),
        HistoryAction::Tools { id, range, before } => {
            json!({"op":"tools","run":id,"range":range,"before":before})
        },
        _ => return None,
    })
}
fn adapt(
    reply: HistoryReply,
    run: &str,
    live: Option<&WebLiveAgent>,
    label: Option<&palette::AgentLabels>,
    retargeted: bool,
    requested_agent: Option<&str>,
    searching: bool,
) -> Result<Value> {
    match reply {
        HistoryReply::Reader {
            header,
            markdown,
            tool,
        } => Ok(json!({"header":header,"markdown":markdown,"tool":tool})),
        HistoryReply::Run {
            mut header,
            suppressed_result_revisions,
            activity_ranges,
            events,
            rows,
            status,
        } => {
            if let Some(live) = live {
                header
                    .settings
                    .clone_from(&live.pane.process.agent_settings);
                header.name.clone_from(&live.header.name);
                header.status.clone_from(&live.header.status);
                header.location.clone_from(&live.header.location);
                header.task.clone_from(&live.header.task);
                header.details = format!("{}\n{}", live.details, header.details);
                if let Some(label) = label {
                    header.project.clone_from(&label.project);
                    header.branch.clone_from(&label.branch);
                }
                if header.project.is_empty() {
                    header.project.clone_from(&live.header.project);
                }
                if let Some(session_id) = &live.header.session_id {
                    header.session_id.clone_from(session_id);
                }
            }
            let action = |id: &str| rows.iter().find(|r| r.id == id).map(|r| &r.action);
            let run_id = |id| match action(id) {
                Some(HistoryAction::Run { id, .. }) => Some(id),
                _ => None,
            };
            let next_from = match action("continue") {
                Some(HistoryAction::Run { from, .. }) => *from,
                _ => None,
            };
            let requests: BTreeMap<_, _> = rows
                .iter()
                .filter_map(|r| {
                    let mut request = navigation(&r.action)?;
                    // Keep current-run browsing live-bound even while its agent is gone.
                    // Lineage links deliberately inspect stored runs, including self-links.
                    if !matches!(r.id.as_str(), "previous" | "origin")
                        && matches!(&r.action,
                            HistoryAction::Run { id, .. } | HistoryAction::Conversation { id, .. }
                            if id == run)
                        && let Some(agent) = requested_agent
                    {
                        request["agent"] = json!(agent);
                    }
                    Some((r.id.clone(), request))
                })
                .collect();
            let events: Vec<_> = events.into_iter().map(|e| {
                let action = if searching { HistoryAction::Hit { id: run.into(), revision: e.revision } }
                    else if let Some(range) = &e.range { HistoryAction::Tools { id: run.into(), range: range.clone(), before: None } }
                    else { HistoryAction::Event { id: run.into(), revision: e.revision } };
                json!({"revision":e.revision,"revisions":if e.range.is_none() {vec![e.revision]} else {vec![]},
                    "range":e.range,"kind":e.kind,"created_at_ms":e.created_at_ms,"time":e.time,
                    "truncated":e.truncated,"tool_calls":e.tool_calls,"markdown":e.markdown,"request":navigation(&action)})
            }).collect();
            Ok(
                json!({"run":run,"retargeted":retargeted,"agent_gone":requested_agent.is_some() && live.is_none(),"live":live.map(|a| row(a,label)),
                "header":{"name":header.name,"status":header.status,"location":header.location,"started":header.started,
                    "task":header.task,"project":header.project,"branch":header.branch,"session_id":header.session_id,
                    "model":header.settings.model,"effort":header.settings.effort,"details":header.details_text()},
                "events":events,"earlier":action("earlier").is_some(),"next_from":next_from,
                "previous_run":run_id("previous"),"origin_run":run_id("origin"),"resumable":false,
                "suppressed_result_revisions":suppressed_result_revisions,
                "activity_ranges":activity_ranges,"navigation":requests,"status":status}),
            )
        },
        HistoryReply::Rows { .. } => Err(error("failed", "Unexpected history navigation")),
    }
}

fn web_error(e: WebFocusError) -> Error {
    match e {
        WebFocusError::TargetChanged => {
            error("target_changed", "Agent disappeared or changed identity")
        },
        WebFocusError::NoTerminal => error("unavailable", "No terminal attached"),
        WebFocusError::Unavailable(message) => error("unavailable", message),
        WebFocusError::Failed(message) => error("failed", message),
    }
}

fn manage(
    agent: WebAgentRef,
    action: WebManageAction,
    client: ClientId,
    senders: &ThreadSenders,
) -> Result<Value> {
    let (reply, rx) = crossbeam::channel::bounded(1);
    let deadline = Instant::now() + Duration::from_secs(5);
    senders
        .send_to_screen(ScreenInstruction::WebManageAgent {
            agent,
            action,
            client,
            deadline,
            reply,
        })
        .map_err(|e| error("failed", e.to_string()))?;
    match rx
        .recv_deadline(deadline)
        .map_err(|_| {
            error(
                "unavailable",
                "Request timed out. Refresh Agents to check the result.",
            )
        })?
        .map_err(web_error)?
    {
        WebManageResult::Destinations(inventory) => Ok(json!(inventory)),
        WebManageResult::Moved => Ok(json!({"ok":true})),
        WebManageResult::Closed { session, group } => {
            Ok(json!({"ok":true, "session":session, "group":group}))
        },
    }
}

fn launch(
    launch: WebLaunch,
    client: ClientId,
    senders: &ThreadSenders,
    data: &DataAccess,
) -> Result<Value> {
    use super::{
        agent_launch::{prepare_agent_with_plan, OpeningPromptPolicy},
        launch_transaction::{LaunchPreflight, LaunchSource},
    };
    use yinz_agent_runtime::launch::OfferedProvider;
    use yinz_types::agent::{control::AgentPlacement, launch::LaunchRequest, AgentSpawnSpec};

    let WebLaunch {
        submission_id: id,
        kind,
        project,
        checkout,
        group,
    } = launch;
    let (path, branch) = match checkout {
        Checkout::Existing { path } => (Some(path), None),
        Checkout::New { branch } => (None, Some(branch)),
    };
    // Hash only the submitted intent. Project settings and available branches
    // can change while a browser is recovering the original receipt.
    let request = LaunchRequest {
        placement: group.map_or(AgentPlacement::NewTab(None), AgentPlacement::NewTabInGroup),
        spec: AgentSpawnSpec {
            kind: Some(kind.clone()),
            branch: branch.clone(),
            ..Default::default()
        },
        project: Some(project.clone()),
        cwd: path.clone(),
        remote_host: None,
        new_project: None,
        metadata: Default::default(),
    };
    let project = palette::AgentProject::Registered(project);
    let resolve =
        || palette_agents::project_launch(&kind, &project, path.as_deref(), branch.clone(), data);
    let cause = RefCell::new(None);
    let response = super::launch_transaction::launch_with_preflight(
        id,
        request,
        client,
        senders,
        data,
        OpeningPromptPolicy::Reject,
        None,
        Some(kind.clone()),
        LaunchSource::Web,
        |spec| {
            let provider = OfferedProvider::resolve(&kind).ok_or("Choose an offered provider")?;
            let (placeholder, _) = provider.plan(spec)?;
            let (_, cwd) = resolve()?;
            let original = CheckoutIdentity::open(&cwd)?;
            let paths = agent_control::session_paths(senders)?;
            Ok(LaunchPreflight {
                source_pane: None,
                placeholder: Some(placeholder),
                prepare: Some(keep_cause(&cause, move |spec| {
                    let (current, cwd) = resolve()?;
                    original.verify(&cwd)?;
                    *spec = current;
                    spec.env
                        .insert(yinz_types::agent::AGENT_PANE_ENV.into(), "1".into());
                    prepare_agent_with_plan(
                        &paths,
                        spec,
                        cwd,
                        None,
                        data,
                        &senders.session.current(),
                        |spec| provider.plan(spec),
                    )
                })),
            })
        },
    );
    launch_reply(response, cause.into_inner(), &kind, senders, || {
        resolve().ok().map(|(_, root)| root)
    })
}

/// Keep why `prepare` failed. The transaction's message adds advice to inspect the launch
/// before retrying, which is wrong once the receipt says that nothing started.
fn keep_cause<'a>(
    cause: &'a RefCell<Option<String>>,
    prepare: impl FnOnce(
            &mut yinz_types::agent::AgentSpawnSpec,
        ) -> std::result::Result<
            super::agent_launch::PreparedAgent,
            super::agent_launch::AgentSpawnError,
        > + 'a,
) -> super::launch_transaction::Preparation<'a> {
    Box::new(move |spec| {
        prepare(spec).inspect_err(|error| *cause.borrow_mut() = Some(error.cause.clone()))
    })
}

/// What a failed attempt to make a new checkout left in the repository, such as a worktree
/// whose checkout hook failed. Git is asked now, because it removes most failed attempts itself.
fn kept_checkout(
    attempts: &[yinz_types::agent::launch::GitResource],
    repository: impl FnOnce() -> Option<std::path::PathBuf>,
) -> Option<(String, &'static str)> {
    use super::agent_launch::{available_worktrees, branch_exists};
    use yinz_types::agent::launch::ResourceOwnership;
    let (path, branch) = attempts
        .iter()
        .filter(|attempt| attempt.ownership == ResourceOwnership::RetainedAttempt)
        .find_map(|attempt| Some((&attempt.path, attempt.branch.as_ref()?)))?;
    let root = repository()?;
    // The Worktree menu's own list: advise choosing only what it offers.
    let path = path.canonicalize().ok();
    let worktree = available_worktrees(&root)
        .unwrap_or_default()
        .into_iter()
        .find(|worktree| path.is_some() && worktree.path.canonicalize().ok() == path);
    if let Some(worktree) = worktree {
        // A hook can detach the checkout or switch its branch, so name what is there now.
        let name = worktree
            .branch
            .unwrap_or_else(|| worktree.path.display().to_string());
        return Some((
            format!("worktree {name}"),
            ": choose it under Worktree to use it",
        ));
    }
    branch_exists(&root, branch).then(|| (format!("branch {branch}"), ""))
}

/// `cause` is why preparation failed, known only to the call that ran it. `repository` is where
/// a new checkout would have been made.
fn launch_reply(
    response: AgentResponse,
    cause: Option<String>,
    kind: &str,
    senders: &ThreadSenders,
    repository: impl FnOnce() -> Option<std::path::PathBuf>,
) -> Result<Value> {
    use yinz_types::agent::launch::{LaunchOutcome, LaunchReason, ProcessState};
    let receipt = response
        .launch
        .ok_or_else(|| error("unavailable", "Launch receipt unavailable"))?;
    match receipt.outcome {
        LaunchOutcome::Started if response.outcome != AgentOutcome::Ok => Err(error(
            "launch_failed",
            "The agent started, but its original pane is no longer available.",
        )),
        LaunchOutcome::Started => {
            let spawned = receipt
                .spawned
                .ok_or_else(|| error("unavailable", "Launch receipt has no pane"))?;
            Ok(
                json!({"session":senders.session.current(), "pane_id":spawned.pane_id.to_string(), "kind":kind}),
            )
        },
        // Keep the transaction's guidance, such as "do not spawn again", for the browser.
        LaunchOutcome::Unknown => Err(error(
            "launch_unknown",
            response
                .message
                .unwrap_or_else(|| "Launch outcome is uncertain.".into()),
        )),
        LaunchOutcome::Pending => Err(error(
            "unavailable",
            response
                .message
                .unwrap_or_else(|| "Launch outcome is pending. Check this launch again.".into()),
        )),
        LaunchOutcome::Rejected | LaunchOutcome::Cancelled
            if receipt.reason
                == Some(yinz_types::agent::launch::LaunchReason::RequestedGroupClosed) =>
        {
            Err(error(
                "destination_closed",
                "The launch destination has closed.",
            ))
        },
        // Preparation failed before anything ran and the reserved pane is gone, so a corrected
        // launch under a new ID cannot start a second agent. A checkout or branch that Git made
        // before it failed stays, and is named before the cause because the browser shortens long
        // messages. The receipt omits the cause: a replay has none.
        LaunchOutcome::Failed
            if receipt.reason == Some(LaunchReason::PrepareFailed)
                && receipt.process == ProcessState::NotStarted
                && !receipt.resources.cleanup_pending =>
        {
            let kept = kept_checkout(&receipt.resources.git, repository);
            let message = match (kept, cause) {
                (None, Some(cause)) => format!("No agent was started: {cause}"),
                (None, None) => "No agent was started: preparing the checkout failed. \
                                 Check the branch and worktree, then start again."
                    .into(),
                (Some((name, advice)), Some(cause)) => {
                    format!("No agent was started, but {name} was kept{advice}. {cause}")
                },
                // A later launch can have made it since, so only its presence is certain.
                (Some((name, advice)), None) => format!(
                    "No agent was started, but {name} exists{advice}. \
                     Preparing the checkout failed."
                ),
            };
            Err(error("launch_rejected", message))
        },
        outcome => {
            let code = match (outcome, receipt.reason) {
                (_, Some(LaunchReason::SourceChanged)) => "target_changed",
                (_, Some(LaunchReason::TransportUnavailable)) => "unavailable",
                (_, Some(LaunchReason::SourceLookupFailed)) => "failed",
                (LaunchOutcome::Rejected, _) => "invalid",
                (LaunchOutcome::Conflict, _) => "launch_conflict",
                _ => "launch_failed",
            };
            Err(error(
                code,
                response
                    .message
                    .unwrap_or_else(|| format!("Launch {outcome:?} ({:?})", receipt.reason)),
            ))
        },
    }
}

fn launch_from_agent(
    id: String,
    agent: WebAgentRef,
    fork_provider: Option<String>,
    client: ClientId,
    senders: &ThreadSenders,
    data: &DataAccess,
) -> Result<Value> {
    use super::agent_launch::AgentSpawnError;
    use super::agent_launch::OpeningPromptPolicy;
    use super::launch_transaction::{LaunchPreflight, LaunchSource};
    use std::os::unix::fs::OpenOptionsExt;
    use yinz_agent_runtime::launch::OfferedProvider;
    use yinz_types::agent::launch::LaunchReason;
    use yinz_types::agent::{control::AgentPlacement, launch::LaunchRequest, AgentSpawnSpec};
    let kind = fork_provider.as_ref().unwrap_or(&agent.kind);
    let resolve = || {
        let live = target(senders, &agent).map_err(|e| {
            let reason = match e.code {
                "target_changed" => LaunchReason::SourceChanged,
                "unavailable" => LaunchReason::TransportUnavailable,
                _ => LaunchReason::SourceLookupFailed,
            };
            AgentSpawnError::from(e.message).with_reason(reason)
        })?;
        if !live.current_session || live.session != senders.session.current() {
            return Err(
                AgentSpawnError::from("Source agent is outside the serving session")
                    .with_reason(LaunchReason::SourceChanged),
            );
        }
        let source = live.terminal_source.ok_or_else(|| {
            AgentSpawnError::from("Source pane changed or is unavailable")
                .with_reason(LaunchReason::SourceChanged)
        })?;
        let cwd = palette_agents::source_directory(
            live.pane
                .process
                .agent
                .as_ref()
                .ok_or("Source agent closed")?,
            live.pane.process.cwd.as_deref(),
        )?;
        Ok((source, cwd.to_owned(), live.pane.process.target))
    };
    let cause = RefCell::new(None);
    let response = super::launch_transaction::launch_with_preflight(
        id,
        LaunchRequest {
            placement: AgentPlacement::Automatic,
            spec: AgentSpawnSpec {
                kind: Some(kind.clone()),
                ..Default::default()
            },
            project: None,
            cwd: None,
            remote_host: None,
            new_project: None,
            metadata: Default::default(),
        },
        client,
        senders,
        data,
        OpeningPromptPolicy::Reject,
        None,
        Some(kind.clone()),
        LaunchSource::WebAgent {
            agent: agent.clone(),
            fork_provider: fork_provider.clone(),
        },
        |spec| {
            if fork_provider.as_ref() == Some(&agent.kind) {
                return Err("Choose a different provider".into());
            }
            let provider = if fork_provider.is_some() {
                OfferedProvider::resolve(kind)
            } else {
                OfferedProvider::from_live_agent(kind)
            }
            .ok_or("Provider is unavailable")?;
            let pinned = resolve()?;
            let (source_pane, cwd, target) = &pinned;
            let paths = agent_control::session_paths(senders)?;
            let (mut command, _) = provider.plan(&AgentSpawnSpec {
                hooks: Some(!target.is_remote()),
                ..spec.clone()
            })?;
            command.target = target.clone();
            let mut prepared = palette_agents::prepare_existing_command(&paths, cwd, command)?;
            palette_agents::mark_agent_command(&mut prepared.command);
            let directory = if target.is_remote() {
                None
            } else {
                Some(
                    std::fs::OpenOptions::new()
                        .read(true)
                        .custom_flags(libc::O_DIRECTORY)
                        .open(cwd)
                        .map_err(|e| format!("Open source directory: {e}"))?,
                )
            };
            Ok(LaunchPreflight {
                source_pane: Some(source_pane.clone()),
                placeholder: Some(prepared.command.clone()),
                prepare: Some(keep_cause(&cause, move |_| {
                    if resolve()? != pinned {
                        return Err(AgentSpawnError::from(
                            "Source agent changed during pane reservation",
                        )
                        .with_reason(LaunchReason::SourceChanged));
                    }
                    if let Some(directory) = directory
                        && file_identity(directory.metadata())?
                            != file_identity(std::fs::metadata(&prepared.cwd))?
                    {
                        return Err("Source directory changed during pane reservation".into());
                    }
                    Ok(prepared)
                })),
            })
        },
    );
    // Dupe and Fork run where their source does, so they make no checkout.
    launch_reply(response, cause.into_inner(), kind, senders, || None)
}

fn launch_status(
    id: &str,
    agent: &WebAgentRef,
    senders: &ThreadSenders,
    data: &DataAccess,
) -> Result<Value> {
    use yinz_types::agent::launch::{LaunchOutcome, WorkerDisposition};

    let instance = yinz_bus::agent_launch::server_instance();
    if !id.starts_with(&format!("{instance}.")) {
        return Err(error(
            "target_changed",
            "The server restarted after this launch.",
        ));
    }
    let live = target(senders, agent)?;
    let changed = || {
        error(
            "target_changed",
            "The original launched agent is no longer available.",
        )
    };
    let session = senders.session.current();
    let yinz_types::pane_id::PaneId::Terminal(terminal) = live.pane.id else {
        return Err(changed());
    };
    if !live.current_session
        || live.session != session
        || senders
            .launches
            .gate(terminal)
            .is_none_or(|gate| gate.launch_id != id)
    {
        return Err(changed());
    }
    // Observe after the live snapshot so a worker superseded during that read fails verification.
    let receipt = super::launch_transaction::status(id, senders, data)
        .launch
        .ok_or_else(changed)?;
    if receipt.server_instance != instance
        || receipt.launch_id != id
        || receipt.outcome != LaunchOutcome::Started
        || receipt.disposition != WorkerDisposition::Available
        || receipt
            .spawned
            .is_none_or(|spawned| spawned.pane_id != live.pane.id)
    {
        return Err(changed());
    }
    Ok(json!({"session":session, "pane_id":live.pane.id.to_string(), "agent":agent}))
}

// Keep the original Git directory open across reservation. Even if the entire
// project is replaced at the same pathname its inode cannot be recycled.
pub(super) struct CheckoutIdentity(std::fs::File);

fn file_identity(
    metadata: std::io::Result<std::fs::Metadata>,
) -> std::result::Result<(u64, u64), String> {
    use std::os::unix::fs::MetadataExt;
    metadata
        .map(|m| (m.dev(), m.ino()))
        .map_err(|e| format!("Identify directory: {e}"))
}

impl CheckoutIdentity {
    pub(super) fn open(cwd: &std::path::Path) -> std::result::Result<Self, String> {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(cwd)
            .args(["rev-parse", "--absolute-git-dir"])
            .output()
            .map_err(|e| format!("Identify checkout: {e}"))?;
        if !output.status.success() {
            return Err("Cannot identify selected checkout".into());
        }
        use std::os::unix::ffi::OsStrExt;
        let path = std::ffi::OsStr::from_bytes(
            output.stdout.strip_suffix(b"\n").unwrap_or(&output.stdout),
        );
        std::fs::File::open(path)
            .map(Self)
            .map_err(|e| format!("Open selected Git directory: {e}"))
    }

    pub(super) fn verify(&self, cwd: &std::path::Path) -> std::result::Result<(), String> {
        if !Self::open(cwd)?.matches(&self.0)? {
            return Err("Selected checkout changed during pane reservation".into());
        }
        Ok(())
    }

    pub(super) fn matches(&self, directory: &std::fs::File) -> std::result::Result<bool, String> {
        Ok(file_identity(self.0.metadata())? == file_identity(directory.metadata())?)
    }

    pub(super) fn into_handle(self) -> std::sync::Arc<std::fs::File> {
        self.0.into()
    }
}

fn execute(
    op: Operation,
    call: &AgentViewCall,
    web: &crate::web_host::WebHost,
    senders: &ThreadSenders,
    data: &DataAccess,
) -> Result<Value> {
    let client = call.client;
    let can_read_pane_metadata = call.can_read_pane_metadata;
    match op {
        Operation::LaunchChoices { project } => {
            let registry = project_data::projects::from_rows(
                &agent_control::projects(data).map_err(|e| error("failed", e))?,
            );
            let checkouts = if let Some(name) = project {
                let project = registry
                    .get(&name)
                    .ok_or_else(|| invalid("Project no longer exists"))?;
                super::agent_launch::available_worktrees(std::path::Path::new(&project.root))
                    .map_err(invalid)?
                    .into_iter()
                    .filter_map(|w| Some(json!({"path":w.path.to_str()?, "branch":w.branch})))
                    .collect()
            } else {
                Vec::new()
            };
            Ok(
                json!({"server_instance":yinz_bus::agent_launch::server_instance(),"session":senders.session.current(),"providers":yinz_agent_runtime::launch::offered(), "projects":registry.keys().collect::<Vec<_>>(), "worktrees":checkouts}),
            )
        },
        Operation::Dupe {
            submission_id,
            agent,
        } => launch_from_agent(submission_id, agent, None, client, senders, data),
        Operation::Fork {
            submission_id,
            agent,
            kind,
        } => launch_from_agent(submission_id, agent, Some(kind), client, senders, data),
        Operation::Launch(request) => launch(request, client, senders, data),
        Operation::LaunchStatus {
            submission_id,
            agent,
        } => launch_status(&submission_id, &agent, senders, data),
        Operation::Destinations { agent } => {
            manage(agent, WebManageAction::Destinations, client, senders)
        },
        Operation::Move { agent, destination } => {
            manage(agent, WebManageAction::Move(destination), client, senders)
        },
        Operation::Close { agent } => manage(agent, WebManageAction::Close, client, senders),
        Operation::List {
            pane_annotation_keys,
        } => {
            refresh_web_peers(senders);
            let mut live = snapshot(senders)?;
            live.sort_by(|a, b| {
                (&a.tab_group_session, a.pane.id).cmp(&(&b.tab_group_session, b.pane.id))
            });
            let sources = live
                .iter()
                .enumerate()
                .map(|(slot, agent)| {
                    let mut source = agent.label_source.clone();
                    source.id = slot.to_string();
                    source
                })
                .collect();
            let mut labels = labels(sources, data)?;
            let live: Vec<_> = live
                .into_iter()
                .enumerate()
                .map(|(slot, row)| (row, labels.remove(&slot.to_string())))
                .collect();
            let count = |state: &str| {
                live.iter()
                    .filter(|(a, _)| a.metadata.get("state").is_some_and(|s| s == state))
                    .count()
            };
            let mut seen = HashSet::new();
            let mut ambiguous = HashSet::new();
            for (agent, _) in &live {
                let id = if agent.current_session {
                    Some(agent.id.clone())
                } else {
                    agent.peer_detail_id()
                };
                if let Some(id) = id
                    && !seen.insert(id.clone())
                {
                    ambiguous.insert(id);
                }
            }
            // Explicit selectors belong to custom apps. The builtin asks for none. Resolve
            // its registrations after the snapshot so a retired publisher cannot contribute.
            let (cards, sections) = if can_read_pane_metadata && pane_annotation_keys.is_empty() {
                web.agent_card_snapshot(call.plugin_id, call.generation, true)
            } else {
                (Vec::new(), None)
            };
            let mut keys = pane_annotation_keys;
            for PublishedCard { mapping: card, .. } in &cards {
                if !keys.contains(&card.key) {
                    keys.push(card.key.clone());
                }
            }
            let mut remaining = ANNOTATION_RESPONSE_BYTES;
            let mut display_remaining = ANNOTATION_RESPONSE_BYTES;
            let agents: Vec<_> = live
                .iter()
                .map(|(a, label)| {
                    let mut row = row(a, label.as_ref());
                    row["tab_group_session"] = json!(a.tab_group_session);
                    row["tab_group"] = json!(a.tab_group);
                    if row["ref"]["id"]
                        .as_str()
                        .is_some_and(|id| ambiguous.contains(id))
                    {
                        row.as_object_mut().map(|fields| fields.remove("detail_id"));
                        row["ref"]["session_id"] = json!("");
                        row["can_prompt"] = json!(false);
                        row["prompt_unavailable"] = json!(
                            "Agent identity is ambiguous. Refresh Agents and reopen the card."
                        );
                    } else if can_read_pane_metadata
                        && (a.current_session || row.get("detail_id").is_some())
                    {
                        project_annotations(&mut row, a, &keys, &mut remaining);
                        if !cards.is_empty() {
                            map_agent_cards(&mut row, &cards, &mut display_remaining);
                        }
                    }
                    row
                })
                .collect();
            let mut result = json!({"session":senders.session.current(),"now_ms":agent_proto::agents::now_ms(),
                "counts":{"waiting":count("waiting"),"busy":count("busy"),"idle":count("idle")},
                "agents":agents});
            if let Some(sections) = sections {
                result["plugin_sections"] = json!(sections);
            }
            Ok(result)
        },
        Operation::AssistantReply { agent, run, filter } => {
            let live = target(senders, &agent)?;
            let source = live
                .label_source
                .run
                .as_ref()
                .filter(|source| source.id == run)
                .ok_or_else(|| {
                    error(
                        "target_changed",
                        "The conversation changed. Select an agent again.",
                    )
                })?;
            Ok(
                json!({"reply": history::assistant_reply(data, source, &filter)
                .map_err(|e| error("failed", e))?}),
            )
        },
        Operation::Prompts { query } => Ok(prompts_body(
            // One more than the list shows tells whether there are older ones.
            history::recent_prompts(data, &query, WEB_PROMPTS + 1)
                .map_err(|e| error("failed", e))?,
            &query,
        )),
        Operation::PromptText { id } => {
            let body = history::prompt_text(data, id)
                .map_err(|e| error("failed", e))?
                .map(|text| json!({"text":text}))
                .ok_or_else(|| error("not_found", "This prompt is no longer stored."))?;
            if body.to_string().len() > MAX_RESPONSE_BODY {
                return Err(error("failed", "This prompt is too long to load here."));
            }
            Ok(body)
        },
        Operation::Usage { agent } => {
            let live = detail_target(snapshot(senders)?, &agent)
                .ok_or_else(|| error("not_found", "Agent not found"))?;
            let provider = live
                .pane
                .process
                .agent
                .as_ref()
                .map(yinz_types::agent::AgentInfo::provider_name)
                .unwrap_or_default();
            let usage = if let Some(reason) = live.usage_unavailable {
                ProviderUsage {
                    provider,
                    status: ProviderUsageStatus::Unavailable,
                    observed_at_ms: None,
                    plan: None,
                    windows: vec![],
                    message: Some(reason.into()),
                }
            } else {
                crate::provider_usage::collect(&provider)
            };
            // The palette's own labels, so the web info panel reports the same figures.
            let display = agent_proto::quota::Display::new(
                &usage,
                agent_proto::agents::now_ms().max(0) as u64,
            );
            Ok(json!({"usage":usage,"display":{
                "weekly_label":display.weekly_label,"value":display.value,"stale":display.stale,
                "remaining":display.remaining,"short":display.short,"other":display.other,
                "compact":display.compact,"reset":display.reset}}))
        },
        Operation::Focus { agent } => {
            let live = target(senders, &agent)?;
            let deadline = Instant::now() + Duration::from_secs(5);
            if !live.current_session {
                verify_peer(
                    &socket_dir(senders)?,
                    &live,
                    &agent,
                    WebAgentAction::VerifyFocus,
                    deadline,
                )?;
            }
            let (reply, rx) = crossbeam::channel::bounded(1);
            senders
                .send_to_screen(ScreenInstruction::WebFocusAgent {
                    agent,
                    owner: live.tab_group_session,
                    peer_instance: live.peer_instance,
                    deadline,
                    reply,
                })
                .map_err(|e| error("failed", e.to_string()))?;
            rx.recv_deadline(deadline)
                .map_err(|_| {
                    error(
                        "unavailable",
                        "Focus unavailable. Refresh Agents and try again.",
                    )
                })?
                .map_err(web_error)?;
            Ok(json!(true))
        },
        Operation::SubmissionStatus {
            agent,
            submission_id,
        } => control(
            agent,
            WebAgentAction::SubmissionStatus { submission_id },
            client,
            senders,
            data,
        ),
        Operation::DiscardSubmission {
            agent,
            submission_id,
        } => control(
            agent,
            WebAgentAction::DiscardUnconfirmed { submission_id },
            client,
            senders,
            data,
        ),
        Operation::Prompt {
            agent,
            submission_id,
            text,
        } => control(
            agent,
            WebAgentAction::Prompt {
                text,
                submission_id,
            },
            client,
            senders,
            data,
        ),
        Operation::AnswerQuestion {
            agent,
            run,
            submission,
        } => {
            let live = target(senders, &agent)?;
            let result = question(&live, &agent, run, Some(submission), client, senders, data)?;
            Ok(json!({"submitted": result == true}))
        },
        Operation::Terminal { agent, after } | Operation::TerminalStream { agent, after } => {
            control(
                agent,
                WebAgentAction::Terminal { after },
                client,
                senders,
                data,
            )
        },
        Operation::TerminalInput { agent, data: input } => control(
            agent,
            WebAgentAction::TerminalInput { data: input },
            client,
            senders,
            data,
        ),
        Operation::Screen { agent, lines } => {
            control(agent, WebAgentAction::Read { lines }, client, senders, data)
        },
        Operation::Keys { agent, keys } => control(
            agent,
            WebAgentAction::SendKeys { keys },
            client,
            senders,
            data,
        ),
        Operation::Event { run, revision, tz } => {
            let _ = tz;
            adapt(
                event(data, &run, revision)?,
                &run,
                None,
                None,
                false,
                None,
                false,
            )
        },
        Operation::File { run, path } => run_file(senders, data, &run, &path),
        Operation::Hit { run, revision, tz } => {
            event(data, &run, revision)?;
            adapt(
                read(
                    HistoryAction::Hit {
                        id: run.clone(),
                        revision,
                    },
                    tz.as_deref(),
                    client,
                    senders,
                    data,
                )?,
                &run,
                None,
                None,
                false,
                None,
                false,
            )
        },
        Operation::History {
            pane_annotation_keys,
            agent,
            mut run,
            mut from,
            query,
            tz,
            mut worker,
            mut before,
            mut after_revision,
        } => {
            let live = if let Some(id) = &agent {
                if id.starts_with(PEER_DETAIL_PREFIX) {
                    refresh_web_peers(senders);
                }
                detail_target(snapshot(senders)?, id)
            } else {
                None
            };
            let retargeted = live
                .as_ref()
                .and_then(|a| a.run.as_ref())
                .is_some_and(|id| id != &run);
            if retargeted {
                if let Some(new_run) = live.as_ref().and_then(|a| a.run.as_ref()) {
                    run.clone_from(new_run);
                }
                from = None;
                before = None;
                after_revision = None;
                worker = None;
            }
            let labels = if let Some(a) = &live {
                labels(vec![a.label_source.clone()], data)?
            } else {
                BTreeMap::new()
            };
            let timeline = query.is_empty() && worker.is_none() && pane_annotation_keys.is_empty();
            let action = if query.is_empty() {
                HistoryAction::Conversation {
                    id: run.clone(),
                    worker,
                    before,
                    after_revision: after_revision.or(from),
                }
            } else {
                HistoryAction::Run {
                    id: run.clone(),
                    from,
                    query: query.clone(),
                }
            };
            let mut reply = read(action, tz.as_deref(), client, senders, data)?;
            let recorded = match &mut reply {
                HistoryReply::Run { header, .. } => header.recorded.take(),
                _ => None,
            };
            let mut page = adapt(
                reply,
                &run,
                live.as_ref(),
                live.as_ref().and_then(|a| labels.get(&a.id)),
                retargeted,
                agent.as_deref(),
                !query.is_empty(),
            )?;
            if can_read_pane_metadata
                && let Some(live) = live.as_ref()
                && page["live"].is_object()
            {
                let mut remaining = ANNOTATION_RESPONSE_BYTES;
                project_annotations(
                    &mut page["live"],
                    live,
                    &pane_annotation_keys,
                    &mut remaining,
                );
            }
            if query.is_empty()
                && let Some(id) = agent
                && let Some(live) = live.as_ref()
                && let Some(info) = live.pane.process.agent.as_ref()
                && let Some(session_id) =
                    info.session_id.as_ref().filter(|id| valid_web_identity(id))
            {
                match question(
                    live,
                    &WebAgentRef {
                        id,
                        kind: info.kind.clone(),
                        session_id: session_id.clone(),
                    },
                    run,
                    None,
                    client,
                    senders,
                    data,
                ) {
                    Ok(mut group) if group["permission"].is_object() => {
                        let permission = &mut group["permission"];
                        if permission["kind"] == "tool"
                            && let Some(fields) = permission.as_object_mut()
                            && let Some(input) = fields.remove("input")
                        {
                            // Keep nested arguments in a string for the JSON bridge.
                            // Indentation can inflate a valid input beyond the web response limit.
                            let preview = tool_input_preview(&input).map_err(|e| {
                                error(
                                    "failed",
                                    format!("Cannot format tool permission input: {e}"),
                                )
                            })?;
                            fields.insert("input_preview".into(), Value::String(preview));
                        }
                        page["live"]["pending_permission"] = group;
                    },
                    Ok(group) => page["live"]["pending_question"] = group,
                    Err(error) if error.code == "target_changed" => {
                        page["live"]["pending_question"] = Value::Null
                    },
                    Err(_) => page["live"]["question_unavailable"] = json!(true),
                }
            }
            if timeline
                && can_read_pane_metadata
                && let Some(live) = live.as_ref()
                && let Some(recorded) = recorded
            {
                map_timeline(
                    &mut page,
                    live,
                    &recorded,
                    &web.agent_cards(call.plugin_id, call.generation),
                );
            }
            Ok(page)
        },
        Operation::Tools {
            run,
            revisions,
            range,
            before,
            tz,
        } => {
            if let Some(revisions) = revisions {
                let mut markdown = Vec::new();
                let mut tools = Vec::new();
                let limit = GROUP_FIELD_BYTES / revisions.len();
                for rev in revisions {
                    if let HistoryReply::Reader {
                        markdown: text,
                        tool,
                        ..
                    } = event(data, &run, rev)?
                    {
                        markdown.push(group_preview(text, limit));
                        if !tool.is_empty() {
                            tools.push(group_preview(tool, limit));
                        }
                    }
                }
                Ok(
                    json!({"header":"Retained tools","markdown":markdown.join("\n\n"),"tool":tools.join("\n\n")}),
                )
            } else if let Some(range) = range {
                let page = adapt(
                    read(
                        HistoryAction::Tools {
                            id: run.clone(),
                            range,
                            before,
                        },
                        tz.as_deref(),
                        client,
                        senders,
                        data,
                    )?,
                    &run,
                    None,
                    None,
                    false,
                    None,
                    false,
                )?;
                let markdown = page["events"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|e| {
                        format!(
                            "{} · {}\n{}{}",
                            e["time"].as_str().unwrap_or_default(),
                            e["kind"].as_str().unwrap_or_default(),
                            e["markdown"].as_str().unwrap_or_default(),
                            if e["truncated"] == true {
                                "\n[truncated]"
                            } else {
                                ""
                            }
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n\n");
                Ok(json!({"header":"Retained tools","markdown":markdown,"tool":"","page":page}))
            } else {
                Err(invalid("tools requires a scope"))
            }
        },
    }
}

#[cfg(test)]
#[path = "unit/web_agents.rs"]
pub(crate) mod tests;

#[path = "web_routes.rs"]
pub(crate) mod web_routes;
