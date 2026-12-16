//! Agent service v1 pipes and caller-owned subscription state.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use yinz_types::{
    data::{MessageToPlugin, PipeMessage, PipeSource, SessionInfo},
    internal_ids::PluginId,
};

use crate::{
    agents::StripRow,
    wire::{
        PollReply, AGENT_COUNTS, AGENT_COUNTS_SUBSCRIBE, AGENT_HELLO, AGENT_SNAPSHOT,
        AGENT_SUBSCRIBE,
    },
};

pub const SERVICE_LOCATION: &str = "yinz:agent-service";
const OPEN_REQUEST: &str = "open_request";
const SEQ: &str = "seq";

pub fn hello() -> MessageToPlugin {
    MessageToPlugin::new(AGENT_HELLO)
}

pub fn subscribe(open_request: Option<&str>) -> MessageToPlugin {
    MessageToPlugin::new(AGENT_SUBSCRIBE).with_args(open_request_arg(open_request))
}

/// Discovery failure suppresses the send. A URL can launch another service.
pub fn subscribe_counts(service: Option<PluginId>) -> Option<MessageToPlugin> {
    Some(MessageToPlugin::new(AGENT_COUNTS_SUBSCRIBE).with_destination_plugin_id(service?))
}

pub fn snapshot(
    recipient: PluginId,
    seq: u64,
    reply: &PollReply,
    open_request: Option<&str>,
) -> Result<MessageToPlugin> {
    let payload = serde_json::to_string(reply).context("serializing agent snapshot")?;
    Ok(directed_reply(
        AGENT_SNAPSHOT,
        recipient,
        seq,
        payload,
        open_request_arg(open_request),
    ))
}

pub fn counts(recipient: PluginId, seq: u64, reply: &CountsReply) -> Result<MessageToPlugin> {
    let payload = serde_json::to_string(reply).context("serializing agent counts")?;
    Ok(directed_reply(
        AGENT_COUNTS,
        recipient,
        seq,
        payload,
        BTreeMap::new(),
    ))
}

fn open_request_arg(token: Option<&str>) -> BTreeMap<String, String> {
    token
        .map(|token| (OPEN_REQUEST.into(), token.into()))
        .into_iter()
        .collect()
}

fn directed_reply(
    name: &str,
    recipient: PluginId,
    seq: u64,
    payload: String,
    mut args: BTreeMap<String, String>,
) -> MessageToPlugin {
    args.insert(SEQ.into(), seq.to_string());
    MessageToPlugin::new(name)
        .with_destination_plugin_id(recipient)
        .with_payload(payload)
        .with_args(args)
}

pub fn is_hello(message: &PipeMessage) -> bool {
    message.name == AGENT_HELLO
}

/// Parse the wire value independently of eligibility. Sequence zero can trigger store discovery.
pub fn sequence(message: &PipeMessage) -> Option<u64> {
    let raw = message.args.get(SEQ)?;
    let digits = raw.strip_prefix('+').unwrap_or(raw);
    if !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

fn plugin_sender(message: &PipeMessage) -> Option<PluginId> {
    match message.source {
        PipeSource::Plugin(id) => Some(id),
        _ => None,
    }
}

pub fn service_from_sessions(sessions: &[SessionInfo]) -> Option<PluginId> {
    let mut matches = sessions
        .iter()
        .filter(|session| session.is_current_session)
        .flat_map(|session| &session.plugins)
        .filter_map(|(&id, plugin)| (plugin.location == SERVICE_LOCATION).then_some(id));
    let only = matches.next()?;
    matches.next().is_none().then_some(only)
}

/// The store's URL resolver must return exactly one entry.
pub fn service_from_ids(ids: &[PluginId]) -> Option<PluginId> {
    match ids {
        [id] => Some(*id),
        _ => None,
    }
}

/// Use one sequence per consumer stream. A trusted hello resets the watermark.
/// Protocol v1 has no generation to distinguish messages across a same-ID hello.
#[derive(Debug, Default)]
pub struct ReplySequence {
    service: Option<PluginId>,
    last_accepted: u64,
}

impl ReplySequence {
    pub fn service(&self) -> Option<PluginId> {
        self.service
    }

    /// Returns whether discovery changed, so the bar can clear its display.
    pub fn select(&mut self, service: Option<PluginId>) -> bool {
        if service == self.service {
            return false;
        }
        self.service = service;
        self.last_accepted = 0;
        true
    }

    pub fn accept_hello(&mut self, message: &PipeMessage) -> bool {
        if !is_hello(message) || !self.trusts(message) {
            return false;
        }
        self.last_accepted = 0;
        true
    }

    /// The store re-resolves a mismatched plugin on hello and can broadcast its
    /// subscription even if the hello is untrusted.
    pub fn accept_store_hello(
        &mut self,
        message: &PipeMessage,
        resolve: impl FnOnce() -> Option<PluginId>,
    ) -> bool {
        if !is_hello(message) {
            return false;
        }
        self.resolve_sender(message, resolve);
        self.accept_hello(message)
    }

    /// A null-panes reply advances the sequence. The store keeps its latest
    /// live snapshot in that case.
    pub fn accept_snapshot(
        &mut self,
        message: &PipeMessage,
        resolve: impl FnOnce() -> Option<PluginId>,
    ) -> Option<PollReply> {
        if message.name != AGENT_SNAPSHOT {
            return None;
        }
        let seq = sequence(message)?;
        self.resolve_sender(message, resolve);
        if !self.trusts(message) || seq <= self.last_accepted {
            return None;
        }
        let reply = serde_json::from_str(message.payload.as_deref()?).ok()?;
        self.last_accepted = seq;
        Some(reply)
    }

    pub fn accept_counts(&mut self, message: &PipeMessage) -> Option<CountsReply> {
        if message.name != AGENT_COUNTS || !self.trusts(message) {
            return None;
        }
        let seq = sequence(message)?;
        if seq <= self.last_accepted {
            return None;
        }
        let reply = CountsReply::decode(message.payload.as_deref()?)?;
        self.last_accepted = seq;
        Some(reply)
    }

    fn trusts(&self, message: &PipeMessage) -> bool {
        self.service.is_some() && self.service == plugin_sender(message)
    }

    fn resolve_sender(
        &mut self,
        message: &PipeMessage,
        resolve: impl FnOnce() -> Option<PluginId>,
    ) {
        if plugin_sender(message).is_some() && !self.trusts(message) {
            self.select(resolve());
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SnapshotSubscription<'a> {
    pub requester: Option<PluginId>,
    pub open_request: Option<&'a str>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Subscription<'a> {
    Snapshot(SnapshotSubscription<'a>),
    Counts(PluginId),
}

pub fn decode_subscription(message: &PipeMessage) -> Option<Subscription<'_>> {
    let requester = plugin_sender(message);
    match message.name.as_str() {
        AGENT_SUBSCRIBE => Some(Subscription::Snapshot(SnapshotSubscription {
            requester,
            open_request: requester
                .and_then(|_| message.args.get(OPEN_REQUEST).map(String::as_str)),
        })),
        AGENT_COUNTS_SUBSCRIBE => Some(Subscription::Counts(requester?)),
        _ => None,
    }
}

#[derive(Debug, Default)]
pub struct Subscribers {
    snapshots: Vec<PluginId>,
    counts: Vec<PluginId>,
}

impl Subscribers {
    /// Returns the requester even when it was already registered.
    pub fn register(&mut self, request: Subscription<'_>) -> Option<PluginId> {
        match request {
            Subscription::Snapshot(request) => {
                let id = request.requester?;
                if !self.snapshots.contains(&id) {
                    self.snapshots.push(id);
                }
                Some(id)
            },
            Subscription::Counts(id) => {
                if !self.counts.contains(&id) {
                    self.counts.insert(0, id);
                }
                Some(id)
            },
        }
    }

    pub fn snapshot_recipients<'a>(
        &self,
        request: Option<SnapshotSubscription<'a>>,
    ) -> impl Iterator<Item = (PluginId, Option<&'a str>)> {
        self.snapshots.iter().copied().map(move |id| {
            let token = request
                .filter(|request| request.requester == Some(id))
                .and_then(|request| request.open_request);
            (id, token)
        })
    }

    pub fn count_recipients(
        &self,
        changed: bool,
        requester: Option<PluginId>,
    ) -> impl Iterator<Item = PluginId> {
        let subscribers = if changed { self.counts.as_slice() } else { &[] };
        subscribers
            .iter()
            .copied()
            .chain(requester.filter(|_| !changed))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Working,
    NeedsInput,
    Idle,
    Held,
    Exited,
    Unknown,
}

pub fn row_status(row: &StripRow) -> Option<Status> {
    let StripRow::Agent { text, waiting, .. } = row else {
        return None;
    };
    Some(match text.chars().next_back() {
        Some('■') => Status::Held,
        Some('×') => Status::Exited,
        _ if *waiting => Status::NeedsInput,
        Some('●') => Status::Working,
        Some('!') => Status::NeedsInput,
        Some('○') => Status::Idle,
        _ => Status::Unknown,
    })
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentCounts {
    pub total: u64,
    pub busy: u64,
    pub waiting: u64,
    pub idle: u64,
    pub held: u64,
    pub exited: u64,
    pub unknown: u64,
}

impl AgentCounts {
    pub fn from_rows(rows: &[StripRow]) -> Self {
        let mut counts = Self::default();
        for status in rows.iter().filter_map(row_status) {
            counts.total += 1;
            *match status {
                Status::Working => &mut counts.busy,
                Status::NeedsInput => &mut counts.waiting,
                Status::Idle => &mut counts.idle,
                Status::Held => &mut counts.held,
                Status::Exited => &mut counts.exited,
                Status::Unknown => &mut counts.unknown,
            } += 1;
        }
        counts
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Quota {
    Unknown,
    Remaining { percent: u8, stale: bool },
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct CountsReply {
    #[serde(flatten)]
    pub counts: AgentCounts,
    /// Missing pane: no quota. Present null: the provider's quota is unknown.
    pub weekly_remaining_by_pane: BTreeMap<u32, Option<u8>>,
    pub weekly_stale_by_pane: BTreeMap<u32, bool>,
}

impl CountsReply {
    pub fn quota(&self, pane: u32) -> Option<Quota> {
        Some(match *self.weekly_remaining_by_pane.get(&pane)? {
            None => Quota::Unknown,
            Some(percent @ 0..=100) => Quota::Remaining {
                percent,
                stale: self.weekly_stale_by_pane.get(&pane) == Some(&true),
            },
            Some(_) => return None,
        })
    }

    fn decode(payload: &str) -> Option<Self> {
        let body: Value = serde_json::from_str(payload).ok()?;
        body.as_object()?;
        // The bar bridges the entire JSON value before reading its count and quota fields.
        if !fits_scheme_json(&body, 0, &mut (4 * 1024 * 1024), &mut (64 * 1024 * 1024)) {
            return None;
        }
        let weekly_remaining_by_pane = pane_map(&body["weekly_remaining_by_pane"], |value| {
            if value.is_null() {
                return Some(None);
            }
            let number = value.as_f64()?;
            (number.fract() == 0.0 && (0.0..=100.0).contains(&number)).then_some(Some(number as u8))
        });
        let weekly_stale_by_pane = pane_map(&body["weekly_stale_by_pane"], Value::as_bool);
        Some(Self {
            counts: serde_json::from_value(body).ok()?,
            weekly_remaining_by_pane,
            weekly_stale_by_pane,
        })
    }
}

fn pane_map<T>(value: &Value, parse: impl Fn(&Value) -> Option<T>) -> BTreeMap<u32, T> {
    value
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(key, value)| {
            let id: u32 = key.parse().ok()?;
            if id.to_string() != *key {
                return None;
            }
            Some((id, parse(value)?))
        })
        .collect()
}

// Match the yinz-steel JSON input budget without linking the engine.
fn fits_scheme_json(value: &Value, depth: usize, items: &mut usize, bytes: &mut usize) -> bool {
    if depth > 64 || !spend(items, 1) {
        return false;
    }
    match value {
        Value::String(text) => spend(items, 1) && spend(bytes, text.len()),
        Value::Array(values) => values
            .iter()
            .all(|value| fits_scheme_json(value, depth + 1, items, bytes)),
        Value::Object(values) => values.iter().all(|(key, value)| {
            spend(items, 1)
                && spend(bytes, key.len())
                && fits_scheme_json(value, depth + 1, items, bytes)
        }),
        _ => true,
    }
}

fn spend(remaining: &mut usize, cost: usize) -> bool {
    if cost > *remaining {
        return false;
    }
    *remaining -= cost;
    true
}
