//! Turns agent hooks into entries of a run.
//!
//! These are changes to an [`AgentRun`] in memory: its entries and its revision, never its header.
//! Nothing here reads storage, or knows which pane a run is bound to. Event ids are stored with the
//! entries and outlive the service that wrote them, so their spelling must not change.

use agent_proto::{
    agents::{self, AgentRun, RunEntry, RunEntryKind},
    conversation,
    text::sanitize,
    wire::AgentHook,
};
use serde_json::{json, Value};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use yinz_types::agent::hook_model::HookField;
use yinz_types::agent::{message_sha256, MESSAGE_STREAM_BYTES as STREAM_BYTES};

const STREAM_BATCHES: usize = 16_384;
const INCOMPLETE: &str = "\n[incomplete message: missing or truncated content]";
const OMITTED: &str = "[earlier assistant content omitted from bounded hook payload]";

/// The messages that are still arriving, for every pane.
#[derive(Clone, Debug, Default)]
pub(crate) struct Capture {
    streams: BTreeMap<StreamKey, Stream>,
    // Both ids of each matched occurrence, scoped to the held run. The
    // first feed's id stays on the immutable archive entry.
    paired: BTreeMap<String, BTreeSet<String>>,
    // A Stop can supply the first streams of an item before its other feed.
    // Keep the time of the last matched part while the run is held.
    stop_times: BTreeMap<StreamKey, i64>,
}

/// Two panes can be on one run, and the end of one must not cut off the other's message.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct StreamKey {
    pane: u32,
    run: String,
    turn: String,
    source: String,
    feed: Feed,
}

impl StreamKey {
    /// `display_batches` gives each continuation a fresh stream under the same item.
    fn continuation_of(&self) -> Option<Self> {
        let (source, part) = self.source.rsplit_once(":part:")?;
        (part.parse::<usize>().ok()? > 0).then(|| Self {
            source: source.to_owned(),
            ..self.clone()
        })
    }

    fn codex_time(&self, capture: &Capture, run: &AgentRun, observed: i64) -> i64 {
        if let Some(item) = self.continuation_of()
            && let Some(time) = capture.stop_times.get(&item)
        {
            // A later revision at the prefix's time keeps the answer in order
            // even when the other feed observed the whole item before Stop.
            return *time;
        }
        // A Stop can beat a queued live item, even in the same millisecond.
        // The revision tie-break would otherwise put progress after the answer.
        if self.feed == Feed::CodexItem
            && let Some(end) = run
                .entries
                .iter()
                .rev()
                .find(|entry| {
                    entry.kind == RunEntryKind::Result
                        && entry.conversation_turn_id.as_ref() == Some(&self.turn)
                        && entry.worker_id.is_none()
                })
                .and_then(|entry| entry.created_at_ms)
        {
            return observed.min(end.saturating_sub(1));
        }
        observed
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Feed {
    Message,
    CodexItem,
    CodexStop,
}

#[derive(Clone, Debug, Default)]
struct Stream {
    worker: Option<String>,
    created_at_ms: Option<i64>,
    digest: Option<String>,
    batches: BTreeMap<u64, String>,
    bytes: usize,
    last: Option<u64>,
    incomplete: bool,
}

impl Stream {
    /// Keep one batch. Returns whether the stream has no room for all of it.
    fn add(&mut self, event: &AgentHook, index: u64, is_last: bool, delta: &str) -> bool {
        if is_last {
            self.incomplete |= self.last.is_some_and(|last| last != index);
            self.last = Some(index);
        }
        self.incomplete |= event.message_incomplete();
        if self.batches.contains_key(&index) {
            return false;
        }
        let kept = &delta[..delta.floor_char_boundary(STREAM_BYTES - self.bytes)];
        let has_room = self.batches.len() < STREAM_BATCHES;
        if has_room {
            self.bytes += kept.len();
            self.batches.insert(index, kept.to_owned());
        }
        let overflow = !has_room || kept.len() < delta.len();
        self.incomplete |= overflow;
        overflow
    }

    /// Whether the batches are exactly 0 to the last one.
    fn is_complete(&self) -> bool {
        self.last.is_some_and(|last| {
            self.batches.last_key_value().map(|(index, _)| *index) == Some(last)
                && last.checked_add(1) == u64::try_from(self.batches.len()).ok()
        })
    }

    /// Store what arrived. A message that was cut off is stored without a turn.
    fn store(
        self,
        capture: &mut Capture,
        run: &mut AgentRun,
        key: &StreamKey,
        cut_off: bool,
        now_ms: i64,
    ) {
        let worker = self.worker.as_deref();
        if key.feed == Feed::Message
            && conversation::message_source_exists(&key.source, worker, &run.entries)
        {
            return;
        }
        let text = self.batches.into_values().collect::<String>();
        let time = self.created_at_ms.unwrap_or(now_ms);
        if key.feed == Feed::CodexStop {
            // A partial fallback would shadow a later complete answer. A whole
            // one stands in for the native Result in both directions of replay.
            if cut_off || self.incomplete {
                return;
            }
            let text = sanitize(&text);
            if !text.trim().is_empty() && !answered(run, None, &key.turn, &text) {
                append(
                    run,
                    RunEntry {
                        revision: 0,
                        kind: RunEntryKind::Result,
                        event_id: Some(format!("codex-stop:{}", json!([key.turn, key.source]))),
                        worker_id: None,
                        conversation_turn_id: Some(key.turn.clone()),
                        created_at_ms: Some(time),
                        text,
                        tool: None,
                    },
                );
            }
            return;
        }
        let mut message = Message {
            id: match key.feed {
                Feed::CodexItem => format!("codex-item:{}", json!([key.turn, key.source])),
                _ => message_id(&key.turn, &key.source),
            },
            text: &text,
            turn: Some(&key.turn),
            worker,
            incomplete: cut_off || self.incomplete,
            // A remote bridge's clock can be ahead of the service clock
            // used for a subsequent Stop or StopFailure.
            created_at_ms: if key.feed == Feed::CodexItem {
                time.min(now_ms)
            } else {
                time
            },
        };
        if cut_off {
            // Match before stripping the turn. A late batch can be just the
            // suffix, and a shared prefix alone does not identify a reply.
            let same = |entry: &RunEntry| {
                self.digest.as_ref().is_some_and(|digest| {
                    entry.conversation_turn_id.as_deref() == Some(&key.turn)
                        && entry.worker_id.is_none()
                        && message_sha256(&entry.text) == *digest
                })
            };
            if run.kind == "codex"
                && worker.is_none()
                && (message.paired(capture, run, same)
                    || run
                        .entries
                        .iter()
                        .any(|e| e.kind == RunEntryKind::Result && same(e)))
            {
                return;
            }
            message.turn = None;
        }
        let codex_stream = (!cut_off && run.kind == "codex" && worker.is_none()).then_some(key);
        message.push(capture, run, codex_stream);
    }
}

impl Capture {
    /// Record everything this event says. `stored_tools` has the event ids of the run's tool
    /// entries that are no longer held. Returns whether the run has new entries.
    pub(crate) fn record(
        &mut self,
        pane: u32,
        run: &mut AgentRun,
        stored_tools: &BTreeMap<String, u64>,
        event: &AgentHook,
        now_ms: i64,
    ) -> bool {
        let before = run.revision;
        supplied_messages(self, run, event, now_ms);
        if event.hook_event_name() == "MessageDisplay" {
            self.stream(pane, run, event, now_ms);
        }
        tool_use(run, stored_tools, event, now_ms);
        prose(run, event, now_ms);
        run.revision != before
    }

    /// Add one batch of a streamed message, and store the message once it is whole or full.
    fn stream(&mut self, pane: u32, run: &mut AgentRun, event: &AgentHook, now_ms: i64) {
        let session = event.session_id();
        let turn = event_turn(run, event);
        let (Some(turn), Some(message), Some(index), Some(is_last), Some(delta)) = (
            turn,
            event.message_id(),
            event.index(),
            event.final_batch(),
            event.delta(),
        ) else {
            return;
        };
        if turn.is_empty() || message.is_empty() || session.is_empty() {
            return;
        }
        let worker = event.agent_id();
        let source = match worker {
            Some(worker) => format!("claude:{session}:{worker}:{message}"),
            None => format!("{session}:{message}"),
        };
        let key = StreamKey {
            pane,
            run: run.id.clone(),
            turn,
            source,
            feed: if run.kind == "codex" && event.archive_only() && worker.is_none() {
                match event.source() {
                    Some("codex-item") => Feed::CodexItem,
                    Some("codex-stop") => Feed::CodexStop,
                    _ => Feed::Message,
                }
            } else {
                Feed::Message
            },
        };
        if key.feed == Feed::Message
            && conversation::message_source_exists(&key.source, worker, &run.entries)
        {
            self.streams.remove(&key);
            return;
        }
        let mut stream = self.streams.remove(&key).unwrap_or_else(|| Stream {
            worker: worker.map(str::to_owned),
            created_at_ms: event.message_created_at_ms(),
            digest: event.message_sha256().map(str::to_owned),
            ..Default::default()
        });
        let overflow = stream.add(event, index, is_last, delta);
        if overflow || stream.is_complete() {
            stream.store(self, run, &key, false, now_ms);
        } else {
            self.streams.insert(key, stream);
        }
    }

    pub(crate) fn retain_pairs(&mut self, held: impl Fn(&str) -> bool) {
        self.paired.retain(|run, _| held(run));
        self.stop_times.retain(|key, _| held(&key.run));
    }

    /// Each pane and run with an open stream, once.
    pub(crate) fn open(&self) -> Vec<(u32, String)> {
        let mut open: Vec<_> = self
            .streams
            .keys()
            .map(|key| (key.pane, key.run.clone()))
            .collect();
        open.dedup();
        open
    }

    pub(crate) fn is_open(&self, run: &str) -> bool {
        self.streams.keys().any(|key| key.run == run)
    }

    /// Store this pane's open messages on the run as incomplete. Returns whether the run has new
    /// entries.
    pub(crate) fn cut_off(&mut self, pane: u32, run: &mut AgentRun, now_ms: i64) -> bool {
        let before = run.revision;
        let ended: Vec<_> = self
            .streams
            .extract_if(.., |key, _| key.pane == pane && key.run == run.id)
            .collect();
        for (key, stream) in ended {
            stream.store(self, run, &key, true, now_ms);
        }
        run.revision != before
    }

    /// Forget this pane's open messages. A stored part would keep the whole text from being
    /// recovered later, because both have the same source.
    pub(crate) fn discard(&mut self, pane: u32) {
        self.streams.retain(|key, _| key.pane != pane);
    }
}

/// The turn an event belongs to, for the worker that sent it. The ids a provider gives decide. Only
/// an event without any belongs to its worker's latest prompt.
fn event_turn(run: &AgentRun, event: &AgentHook) -> Option<String> {
    let inferred = |revision: u64| format!("prompt-revision:{revision}");
    if let Some(turn) = event.prompt_id().or(event.turn_id()) {
        return Some(turn.to_owned());
    }
    if event.hook_event_name() == "UserPromptSubmit" {
        return Some(inferred(run.revision + 1));
    }
    let prompt = run.entries.iter().rev().find(|entry| {
        entry.kind == RunEntryKind::Prompt && entry.worker_id.as_deref() == event.agent_id()
    })?;
    let turn = prompt.conversation_turn_id.clone();
    Some(turn.unwrap_or_else(|| inferred(prompt.revision)))
}

/// Append an entry under the run's next revision.
fn append(run: &mut AgentRun, entry: RunEntry) {
    run.revision += 1;
    run.entries.push(RunEntry {
        revision: run.revision,
        ..entry
    });
}

fn message_id(turn: &str, source: &str) -> String {
    format!("message:{}", json!([turn, source]))
}

struct Message<'a> {
    id: String,
    text: &'a str,
    turn: Option<&'a str>,
    worker: Option<&'a str>,
    incomplete: bool,
    created_at_ms: i64,
}

impl Message<'_> {
    /// A JSONL offset and a live item can describe the same occurrence.
    /// Prefer the provider id when both feeds supply it. Otherwise consume
    /// one equal occurrence, remembering the alternate id across windows.
    fn paired(
        &self,
        capture: &mut Capture,
        run: &AgentRun,
        same: impl Fn(&RunEntry) -> bool,
    ) -> bool {
        if run.kind != "codex" || self.turn.is_none() || self.worker.is_some() {
            return false;
        }
        let (other, identity) = if let Some(id) = self.id.strip_prefix("codex-item:") {
            ("message:", id)
        } else if let Some(id) = self.id.strip_prefix("message:") {
            ("codex-item:", id)
        } else {
            return false;
        };
        let paired = capture.paired.entry(run.id.clone()).or_default();
        if paired.contains(&self.id) {
            return true;
        }
        let mut candidate = None;
        for entry in &run.entries {
            let Some(id) = entry.event_id.as_deref() else {
                continue;
            };
            let Some(source) = id.strip_prefix(other) else {
                continue;
            };
            if entry.kind != RunEntryKind::Message
                || entry.worker_id.is_some()
                || paired.contains(id)
            {
                continue;
            }
            if source == identity {
                candidate = Some(id);
                break;
            }
            if candidate.is_none() && same(entry) {
                candidate = Some(id);
            }
        }
        let Some(id) = candidate else { return false };
        paired.insert(id.to_owned());
        paired.insert(self.id.clone());
        true
    }

    fn push(self, capture: &mut Capture, run: &mut AgentRun, codex_stream: Option<&StreamKey>) {
        let mut text = sanitize(self.text);
        if let Some(entry) = run.entries.iter().find(|entry| {
            entry.event_id.as_ref() == Some(&self.id)
                || self.turn.is_some()
                    && entry.kind == RunEntryKind::Result
                    && says(entry, self.worker, self.turn, &text)
        }) {
            if let Some(key) = codex_stream
                && !self.incomplete
                && entry
                    .event_id
                    .as_deref()
                    .is_some_and(|id| id.starts_with("codex-stop:"))
                && let Some(time) = entry.created_at_ms
            {
                let item = key.continuation_of().unwrap_or_else(|| key.clone());
                let matched = capture.stop_times.entry(item).or_insert(time);
                *matched = (*matched).max(time);
            }
            return;
        }
        if self.paired(capture, run, |entry| {
            says(entry, self.worker, self.turn, &text)
        }) {
            return;
        }
        if self.incomplete {
            text.push_str(INCOMPLETE);
        }
        if text.trim().is_empty() {
            return;
        }
        let created_at_ms = codex_stream.map_or(self.created_at_ms, |key| {
            key.codex_time(capture, run, self.created_at_ms)
        });
        let entry = RunEntry {
            worker_id: self.worker.map(str::to_owned),
            conversation_turn_id: self.turn.map(str::to_owned),
            tool: None,
            revision: 0,
            event_id: Some(self.id),
            kind: RunEntryKind::Message,
            text,
            created_at_ms: Some(created_at_ms),
        };
        append(run, entry);
    }
}

/// Whether this entry is the same worker's same text in the same turn.
fn says(entry: &RunEntry, worker: Option<&str>, turn: Option<&str>, text: &str) -> bool {
    entry.worker_id.as_deref() == worker
        && entry.conversation_turn_id.as_deref() == turn
        && entry.text.trim() == text.trim()
}

fn answered(run: &AgentRun, worker: Option<&str>, turn: &str, text: &str) -> bool {
    run.entries.iter().any(|entry| {
        matches!(entry.kind, RunEntryKind::Message | RunEntryKind::Result)
            && says(entry, worker, Some(turn), text)
    })
}

/// Record the assistant messages an event carries, from a transcript or as a worker's last reply.
fn supplied_messages(capture: &mut Capture, run: &mut AgentRun, event: &AgentHook, now_ms: i64) {
    let supplied = event.assistant_messages();
    // Preserve the legacy Claude replay sequence. Conversation readers exclude
    // these transport records, including those stored by older Codex reporters.
    if event.messages_omitted() && run.kind != "codex" {
        let omitted = Message {
            id: format!("omitted:{}", json!([event.session_id(), event.turn_id()])),
            text: OMITTED,
            turn: None,
            worker: None,
            incomplete: false,
            created_at_ms: now_ms,
        };
        omitted.push(capture, run, None);
    }
    if !supplied.is_empty() {
        let recorded: Vec<_> = run
            .entries
            .iter()
            .filter(|entry| matches!(entry.kind, RunEntryKind::Message | RunEntryKind::Result))
            .cloned()
            .collect();
        for message in conversation::missing_messages(supplied.to_vec(), &recorded) {
            let message = Message {
                id: message_id(&message.turn_id, &message.source_id),
                text: &message.text,
                turn: Some(&message.turn_id),
                worker: message.worker_id.as_deref().or(event.agent_id()),
                incomplete: message.incomplete,
                created_at_ms: message.created_at_ms.unwrap_or(now_ms),
            };
            message.push(capture, run, None);
        }
    }
    if event.hook_event_name() == "SubagentStop" && event.agent_type() != Some("") {
        worker_reply(capture, run, event, now_ms);
    }
}

/// Record a worker's last reply if no captured message accounts for it.
fn worker_reply(capture: &mut Capture, run: &mut AgentRun, event: &AgentHook, now_ms: i64) {
    let Some(reply) = event.last_assistant_message() else {
        return;
    };
    let worker = event.agent_id().unwrap_or("unknown");
    let turn = event_turn(run, event);
    let text = sanitize(reply);
    // The supplied final reply counts even if the run already had it and it was not added again.
    let supplied = event.agent_id().is_some_and(|worker| {
        event
            .assistant_messages()
            .iter()
            .rfind(|message| message.worker_id.as_deref() == Some(worker))
            .is_some_and(|message| sanitize(&message.text).trim() == text.trim())
    });
    let captured = turn.as_deref().is_some_and(|turn| {
        !turn.is_empty()
            && run.entries.iter().any(|entry| {
                entry.kind == RunEntryKind::Message && says(entry, Some(worker), Some(turn), &text)
            })
    });
    if supplied || captured {
        return;
    }
    let id = json!([
        event.session_id(),
        event.turn_id().unwrap_or_default(),
        worker
    ]);
    let message = Message {
        id: format!("subagent:{id}"),
        text: reply,
        turn: turn.as_deref(),
        worker: Some(worker),
        incomplete: false,
        created_at_ms: now_ms,
    };
    message.push(capture, run, None);
}

/// Record the call or the result of a tool.
fn tool_use(
    run: &mut AgentRun,
    stored_tools: &BTreeMap<String, u64>,
    event: &AgentHook,
    now_ms: i64,
) {
    let Some(tool) = event.tool_capture() else {
        return;
    };
    let event_id = tool.event_id();
    if let Some(id) = &event_id
        && (stored_tools.contains_key(id)
            || run
                .entries
                .iter()
                .any(|entry| entry.event_id.as_ref() == Some(id)))
    {
        return;
    }
    let entry = RunEntry {
        worker_id: tool.worker_id.clone(),
        conversation_turn_id: event_turn(run, event),
        revision: 0,
        event_id,
        kind: if tool.status == "requested" {
            RunEntryKind::ToolCall
        } else {
            RunEntryKind::ToolResult
        },
        text: tool.text(),
        created_at_ms: Some(now_ms),
        tool: Some(tool.clone()),
    };
    append(run, entry);
}

/// Record a prompt, plan, question or result.
fn prose(run: &mut AgentRun, event: &AgentHook, now_ms: i64) {
    // A clipped Codex Stop is lifecycle evidence only. Entries are append-only,
    // so storing a prefix here would shadow a full item arriving later.
    if run.kind == "codex" && event.hook_event_name() == "Stop" && event.message_incomplete() {
        return;
    }
    let source = safe_tool_input(event);
    let Some((kind, text)) = agents::run_entry(&source) else {
        return;
    };
    let event_id = stop_event_id(event, &text).or_else(|| agents::run_event_id(&source, &text));
    let turn = event_turn(run, event);
    let is_stop = matches!(event.hook_event_name(), "Stop" | "StopFailure");
    let answered = is_stop
        && turn
            .as_deref()
            .is_some_and(|turn| answered(run, event.agent_id(), turn, &text));
    let repeated = match &event_id {
        Some(id) => run
            .entries
            .iter()
            .any(|entry| agents::entry_event_id(entry).as_deref() == Some(id)),
        // Without an id only an immediate repeat is the same event.
        None => run
            .entries
            .last()
            .is_some_and(|last| last.kind == kind && last.text == text),
    };
    if answered || repeated {
        return;
    }
    let entry = RunEntry {
        worker_id: event.agent_id().map(str::to_owned),
        conversation_turn_id: turn,
        tool: None,
        revision: 0,
        event_id,
        kind,
        text,
        created_at_ms: Some(now_ms),
    };
    append(run, entry);
}

/// The parent's result has no id from its provider, so its turn and text identify it.
fn stop_event_id(event: &AgentHook, text: &str) -> Option<String> {
    let turn = event.turn_id().filter(|turn| !turn.is_empty())?;
    (event.hook_event_name() == "Stop" && event.agent_id().is_none())
        .then(|| format!("stop:{}", json!([turn, text.trim()])))
}

/// The event with the arguments and call id that tool capture made safe to store.
fn safe_tool_input(event: &AgentHook) -> Cow<'_, AgentHook> {
    let Some(tool) = event.tool_capture() else {
        return Cow::Borrowed(event);
    };
    let mut safe = event.clone();
    if tool.metadata_redacted || tool.metadata_truncated {
        safe.tool_mut().tool_use_id = HookField::from(tool.identity.clone());
    }
    if let Some(arguments) = &tool.arguments {
        let text = &arguments.text;
        // A bounded preview can have lost the end of its JSON.
        let input = serde_json::from_str::<Value>(text)
            .unwrap_or_else(|_| json!({"plan": text, "questions": [{"question": text}]}));
        safe.tool_mut().tool_input = HookField::Set(input);
    }
    Cow::Owned(safe)
}

#[cfg(test)]
#[path = "unit/capture.rs"]
pub(crate) mod tests;
