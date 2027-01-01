//! The flat hook JSON adapter: where a hook enters as flat JSON and where it leaves as flat JSON.
//!
//! Inside the host a hook is an [`AgentHook`]. The flat struct here, [`HookEvent`], is the wire
//! shape, and nothing outside this module names it. [`AgentHook`]'s own `Serialize` and
//! `Deserialize` delegate to it, so every JSON serializer reads and writes
//! exactly the bytes the flat struct does: its key order, its explicit `null`s for the fields it
//! always writes, its skipped defaults, the `tool_call_id` and `isError` input aliases, unknown
//! keys dropped, repeated control fields rejected and repeated usage discarded. Serde reports errors
//! with positions. Deserializing gives the canonical model of what the flat struct read: the
//! model [`AgentHook::from_flat`] builds from the JSON the flat struct writes.
//!
//! - Text ingress is [`AgentHook::from_json`], which parses the text once.
//! - Egress is serde: `AgentEvent.raw`, the observer's stdin and the host's own confirmations are
//!   all serialized through it, and [`AgentHook::broadcast`] prunes through it.
//! - The raw-JSON overlays some hosts write onto the hook as it arrived, so its unknown keys
//!   survive, are the `write_*` methods here. They write the provider evidence under its flat
//!   names, which no other module spells.
//!
//! [`AgentHook::from_flat`] and [`AgentHook::to_flat`] in `hook_model` are the lossless half of
//! the adapter, over a `serde_json::Map`. They are not used at text ingress, whose acceptance
//! and normalization are the flat struct's.

use super::hook_model::{
    present, AgentHook, AgyEvidence, Checked, ClaudeEvidence, CodexEvidence, HookEnvelope,
    HookField, MessagePayload, MuseEvidence, NotificationPayload, PromptPayload, ProviderEvidence,
    ToolPayload,
};
use super::CapturedMessage;
use serde::de::{
    value::{MapAccessDeserializer, SeqAccessDeserializer},
    DeserializeSeed, IgnoredAny, IntoDeserializer, MapAccess, SeqAccess, Visitor,
};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map, Value};

/// The flat hook, as its JSON arrives: the wire shape [`AgentHook`]'s serde delegates to.
///
/// Every field but the event name is optional, because the payload's shape differs between
/// events and between versions, and an unrecognised one must not cost us the event.
///
/// Deliberately *not* named for `input::hooks::HookPoint`, which is a different mechanism
/// entirely — that one is yinz handing a moment of its own to a plugin.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct HookEvent {
    /// `SessionStart`, `PreToolUse`, `Stop`, … — see [`AgentHook::state`].
    pub hook_event_name: String,
    /// Claude Code's own session id. Kept so a pane that is restarted in place can be told
    /// from one that merely went quiet.
    #[serde(default)]
    pub session_id: String,
    #[serde(
        default,
        deserialize_with = "usage",
        skip_serializing_if = "Option::is_none"
    )]
    pub session_usage: Option<super::SessionUsage>,
    #[serde(
        default,
        deserialize_with = "setting",
        skip_serializing_if = "Option::is_none"
    )]
    pub model: Option<String>,
    #[serde(
        default,
        deserialize_with = "setting",
        skip_serializing_if = "Option::is_none"
    )]
    pub effort: Option<String>,
    /// Provider turn identity, preserved even when prose is pruned.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<String>,
    /// Claude's submitted prompt identity and host-side turn confirmation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transcript_path: Option<String>,
    #[serde(
        default,
        rename = "_yinz_claude_turn_complete",
        skip_serializing_if = "Option::is_none"
    )]
    pub claude_turn_complete: Option<bool>,
    /// Positive linked answer boundary; absent for legacy or registry-only completion.
    #[serde(
        default,
        rename = "_yinz_claude_answered",
        skip_serializing_if = "Option::is_none"
    )]
    pub claude_answered: Option<bool>,
    #[serde(
        default,
        rename = "_yinz_claude_interrupted",
        skip_serializing_if = "Option::is_none"
    )]
    pub claude_interrupted: Option<bool>,
    /// Preceding transcript prompt for a recovered queued human acceptance. Internal
    /// evidence only: it cannot acknowledge submitted input or start another observer.
    #[serde(
        default,
        rename = "_yinz_claude_recovered_after",
        skip_serializing_if = "Option::is_none"
    )]
    pub claude_recovered_after: Option<String>,
    /// Claude's session registry status after this prompt's confirmed turn: still working in
    /// the background (`busy`, `shell` or `waiting`) or idle. Absent when the registry is
    /// unavailable. [`CLAUDE_BACKGROUND_IDLE`] later reports `false` for a `true` turn.
    #[serde(
        default,
        rename = "_yinz_claude_background",
        skip_serializing_if = "Option::is_none"
    )]
    pub claude_background: Option<bool>,
    /// Bounded host-local positive notification evidence; independent of registry sampling.
    #[serde(
        default,
        rename = "_yinz_claude_notifications",
        skip_serializing_if = "Option::is_none"
    )]
    pub claude_notifications: Option<super::claude_notifications::Evidence>,
    /// Optional local registry evidence. Independent of parent/worker tool attribution.
    #[serde(
        default,
        rename = "_yinz_claude_permission",
        skip_serializing_if = "Option::is_none"
    )]
    pub claude_permission: Option<super::claude_permissions::Sample>,
    /// Antigravity's host-side turn confirmation.
    #[serde(
        default,
        rename = "_yinz_agy_turn_complete",
        skip_serializing_if = "Option::is_none"
    )]
    pub agy_turn_complete: Option<bool>,
    /// The CLI's status command verified the installed Antigravity hooks.
    #[serde(
        default,
        rename = "_yinz_agy_hooks_ready",
        skip_serializing_if = "Option::is_none"
    )]
    pub agy_hooks_ready: Option<bool>,
    /// [`crate::control::prompt_sha256`] of the prompt, taken before pruning.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_sha256: Option<String>,
    /// Bridge selection announcement; only verified idle Codex conversations may bootstrap readiness.
    #[serde(
        default,
        rename = "_yinz_codex_hooks_ready",
        skip_serializing_if = "Option::is_none"
    )]
    pub codex_hooks_ready: Option<bool>,
    /// Launcher verification of installed Muse hooks, not composer readiness.
    /// Unpinned: Muse speaks no session id until its first turn begins,
    /// so the bootstrap carries an empty one and the first submit binds it.
    #[serde(
        default,
        rename = "_yinz_muse_hooks_ready",
        skip_serializing_if = "Option::is_none"
    )]
    pub muse_hooks_ready: Option<bool>,
    /// Why a `SessionStart` fired: `startup`, `resume`, `clear`, `compact`, or `fork`.
    #[serde(default)]
    pub source: Option<String>,
    /// The folder Claude Code is working in, which is not always the pane's shell folder —
    /// the agent is what moved, and this is the one that says where to.
    #[serde(default)]
    pub cwd: Option<String>,
    /// Which notification this is, on a `Notification`. Most of them say nothing about whether
    /// the user is being waited on; [`hook_state_for`] is where the ones that do are named.
    #[serde(default)]
    pub notification_type: Option<String>,
    /// Pi's ui_prompt_start kind. Older reporters supplied only the dialog title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pi_dialog_kind: Option<String>,
    /// The provider's identity for one tool call. Accept the alternate `tool_call_id` spelling
    /// so both hook formats reach one deduplication path.
    #[serde(default, alias = "tool_call_id")]
    pub tool_use_id: Option<String>,
    /// The tool about to run, or just finished, on a `PreToolUse`/`PostToolUse`.
    #[serde(default)]
    pub tool_name: Option<String>,
    /// That tool's arguments. Free-form, attacker-influenced text of arbitrary size — whatever
    /// is taken from it is truncated hard and drawn as plain text.
    #[serde(default)]
    pub tool_input: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_response: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_interrupt: Option<bool>,
    #[serde(default, alias = "isError", skip_serializing_if = "Option::is_none")]
    pub is_error: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_tool_use_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_capture: Option<super::tool_capture::ToolCapture>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub archive_only: bool,
    /// Work that runs on after the turn, or its end, on any root hook of a provider other
    /// than Claude.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub background_work: Option<super::background::BackgroundReport>,
    /// Whether the composer holds anything, on any root hook of a plugin's provider.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub composer: Option<super::composer::ComposerReport>,
    /// What the agent said last, on a `Stop` or a `StopFailure`.
    ///
    /// Claude Code's own description of the field is "avoids the need to read and parse the
    /// transcript file", and that is exactly what it buys here: a run's timeline keeps the
    /// agent's own words rather than a photograph of its terminal, and the summary made at
    /// the end of the session is made of those. Optional in Claude Code's schema, so a turn
    /// that ended without one contributes nothing.
    ///
    /// Too big for the pane's record - this is read by a plugin off the broadcast event, not
    /// carried on [`super::AgentInfo`].
    #[serde(default)]
    pub last_assistant_message: Option<String>,
    /// The notification's text, on a `Notification`, and the MCP server's question on an
    /// `Elicitation`. Required in both of Claude Code's schemas; optional here for the same
    /// reason every other field is — a missing one must not cost us the event.
    #[serde(default)]
    pub message: Option<String>,
    /// The permission mode the session is in: `default`, `plan`, `acceptEdits`, `auto`,
    /// `dontAsk`, `bypassPermissions`. Carried on every event.
    ///
    /// Providers other than Claude use it to distinguish automatic permission approval.
    /// Claude permission evaluation stays busy; its permission notification establishes a wait.
    #[serde(default)]
    pub permission_mode: Option<String>,
    /// Codex's permission reviewer, supplied by the hook or its matching transcript turn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approvals_reviewer: Option<String>,
    /// What the user just asked for, on a `UserPromptSubmit`.
    ///
    /// Held by a reader so the summary made at the end of the turn can say what the turn was
    /// *for*. A description of an answer with no sight of the question is half a description.
    #[serde(default)]
    pub prompt: Option<String>,
    /// The subagent this event came from, when it came from one at all.
    ///
    /// Present only for a hook firing inside a subagent, which is the one thing that makes a
    /// `Stop`-shaped event not mean the pane's own turn ended: a `SubagentStop` is one worker
    /// finishing while the agent above it works on.
    #[serde(default)]
    pub agent_id: Option<String>,
    /// The subagent's type on a Claude subagent hook, such as `general-purpose`.
    ///
    /// Claude reports an empty type for its own hidden helpers, such as the prompt-suggestion
    /// subagent, which no caller launched.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_id: Option<String>,
    /// Time the message was seen before archive delivery.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_created_at_ms: Option<i64>,
    /// Whole stream identity for matching partial deliveries across Codex feeds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub index: Option<u64>,
    #[serde(default, rename = "final", skip_serializing_if = "Option::is_none")]
    pub final_batch: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delta: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub message_incomplete: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub assistant_messages: Vec<CapturedMessage>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub messages_omitted: bool,
}

fn usage<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<super::SessionUsage>, D::Error> {
    let raw = Box::<serde_json::value::RawValue>::deserialize(deserializer)?;
    Ok(super::SessionUsage::parse(raw.get()))
}

// A provider using structured model metadata must still be able to report its state.
fn setting<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<String>, D::Error> {
    Ok(Value::deserialize(deserializer)?
        .as_str()
        .and_then(super::AgentSettings::label))
}

impl Serialize for AgentHook {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        HookEvent::from(self).serialize(serializer)
    }
}

// Keep serde's duplicate checks for control fields. Only telemetry may fail independently.
struct HookFields<M> {
    map: M,
    seen_usage: bool,
    duplicate_usage: bool,
}

impl<'de, M: MapAccess<'de>> MapAccess<'de> for &mut HookFields<M> {
    type Error = M::Error;

    fn next_key_seed<K: DeserializeSeed<'de>>(
        &mut self,
        seed: K,
    ) -> Result<Option<K::Value>, Self::Error> {
        while let Some(key) = self.map.next_key::<String>()? {
            if key == "session_usage" {
                if self.seen_usage {
                    self.map.next_value::<IgnoredAny>()?;
                    self.duplicate_usage = true;
                    continue;
                }
                self.seen_usage = true;
            }
            return seed.deserialize(key.into_deserializer()).map(Some);
        }
        Ok(None)
    }

    fn next_value_seed<V: DeserializeSeed<'de>>(
        &mut self,
        seed: V,
    ) -> Result<V::Value, Self::Error> {
        self.map.next_value_seed(seed)
    }
}

struct HookVisitor;

impl<'de> Visitor<'de> for HookVisitor {
    type Value = AgentHook;

    fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
        formatter.write_str("struct HookEvent")
    }

    fn visit_map<M: MapAccess<'de>>(self, map: M) -> Result<AgentHook, M::Error> {
        let mut fields = HookFields {
            map,
            seen_usage: false,
            duplicate_usage: false,
        };
        let mut event = HookEvent::deserialize(MapAccessDeserializer::new(&mut fields))?;
        if fields.duplicate_usage {
            event.session_usage = None;
        }
        Ok(AgentHook::from(&event))
    }

    fn visit_seq<S: SeqAccess<'de>>(self, seq: S) -> Result<AgentHook, S::Error> {
        HookEvent::deserialize(SeqAccessDeserializer::new(seq)).map(|event| AgentHook::from(&event))
    }
}

impl<'de> Deserialize<'de> for AgentHook {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_struct("HookEvent", &[], HookVisitor)
    }
}

impl AgentHook {
    /// The one text-ingress parser: flat hook JSON into the model, parsed once.
    ///
    /// Repeated usage invalidates only the snapshot. Other errors retain their line and column.
    pub fn from_json(json: &str) -> serde_json::Result<AgentHook> {
        serde_json::from_str(json)
    }

    /// The canonical hook named `hook_event_name` and carrying nothing else: what parsing
    /// `{"hook_event_name": …}` gives. Host-generated hooks start here.
    pub fn new(hook_event_name: impl Into<String>) -> AgentHook {
        AgentHook::from(&HookEvent {
            hook_event_name: hook_event_name.into(),
            ..HookEvent::default()
        })
    }

    /// This hook as its serde reads it back: the canonical model of the flat hook JSON it
    /// writes. A hook built or edited through the section accessors serializes the same as its
    /// canonical form, and compares equal to it only after this.
    pub fn canonical(&self) -> AgentHook {
        AgentHook::from(&HookEvent::from(self))
    }

    /// Write the Claude evidence the reporting host enriched this hook with onto the hook's raw
    /// JSON, leaving every key it does not set as it arrived: notification evidence, the turn
    /// and prompt identities and the recovered assistant messages, each only when it has one.
    pub fn write_claude_enrichment(&self, raw: &mut Value) -> serde_json::Result<()> {
        if let Some(evidence) = self.claude_notifications() {
            raw[CLAUDE_NOTIFICATIONS] = serde_json::to_value(evidence)?;
        }
        if let Some(turn) = self.turn_id() {
            raw["turn_id"] = turn.into();
        }
        if let Some(prompt) = self.prompt_id() {
            raw["prompt_id"] = prompt.into();
        }
        let messages = self.assistant_messages();
        if !messages.is_empty() {
            raw["assistant_messages"] = serde_json::to_value(messages)?;
        }
        Ok(())
    }

    /// Write the local Claude evidence, notifications and permission sample, onto the hook's raw
    /// JSON. Both are always written, as an explicit `null` when unset, so a value the raw
    /// carried cannot outlive the host's reading of it.
    pub fn write_claude_local_evidence(&self, raw: &mut Value) -> serde_json::Result<()> {
        raw[CLAUDE_NOTIFICATIONS] = serde_json::to_value(self.claude_notifications())?;
        raw[CLAUDE_PERMISSION] = serde_json::to_value(self.claude_permission())?;
        Ok(())
    }

    /// Rewrite the Claude permission sample on the hook's raw JSON when the hook carries one or
    /// the raw already names the key, and say whether it did; otherwise leave the raw alone.
    pub fn write_claude_permission(&self, raw: &mut Value) -> serde_json::Result<bool> {
        let sample = self.claude_permission();
        if sample.is_none() && raw.get(CLAUDE_PERMISSION).is_none() {
            return Ok(false);
        }
        raw[CLAUDE_PERMISSION] = serde_json::to_value(sample)?;
        Ok(true)
    }

    fn claude_notifications(&self) -> Option<&super::claude_notifications::Evidence> {
        self.claude()?.notification_evidence()
    }

    fn claude_permission(&self) -> Option<&super::claude_permissions::Sample> {
        self.claude()?.permission_sample()
    }
}

const CLAUDE_NOTIFICATIONS: &str = "_yinz_claude_notifications";
const CLAUDE_PERMISSION: &str = "_yinz_claude_permission";

/// Antigravity's host-side turn confirmation, as a detached confirmation writes it into the
/// native payload it forwards.
pub(crate) fn native_agy_turn_complete(event: &Value) -> Option<bool> {
    event
        .get("_yinz_agy_turn_complete")
        .and_then(Value::as_bool)
}

/// The Codex bridge's readiness announcement, read from the SessionStart hook it is building
/// before the hook reaches ingress: `Some(true)` only when the selected conversation was idle.
pub fn codex_hooks_ready(hook: &Value) -> Option<bool> {
    hook.get("_yinz_codex_hooks_ready").and_then(Value::as_bool)
}

/// The model of the JSON the flat struct serializes to, without a JSON round trip: the eleven
/// `Option` fields it always writes are [`HookField::Null`] when unset, `session_id` is always
/// present, and the defaulted flags are present only when `true`.
impl From<&HookEvent> for AgentHook {
    fn from(event: &HookEvent) -> Self {
        // Destructured without `..`, so a field added to `HookEvent` stops this from compiling
        // until it is given an owner here.
        let HookEvent {
            hook_event_name,
            session_id,
            session_usage,
            model,
            effort,
            turn_id,
            prompt_id,
            transcript_path,
            claude_turn_complete,
            claude_answered,
            claude_interrupted,
            claude_recovered_after,
            claude_background,
            claude_notifications,
            claude_permission,
            agy_turn_complete,
            agy_hooks_ready,
            prompt_sha256,
            codex_hooks_ready,
            muse_hooks_ready,
            source,
            cwd,
            notification_type,
            pi_dialog_kind,
            tool_use_id,
            tool_name,
            tool_input,
            tool_response,
            error,
            is_interrupt,
            is_error,
            duration_ms,
            parent_tool_use_id,
            tool_capture,
            archive_only,
            background_work,
            composer,
            last_assistant_message,
            message,
            permission_mode,
            approvals_reviewer,
            prompt,
            agent_id,
            agent_type,
            message_id,
            message_created_at_ms,
            message_sha256,
            index,
            final_batch,
            delta,
            message_incomplete,
            assistant_messages,
            messages_omitted,
        } = event;
        AgentHook {
            envelope: HookEnvelope {
                hook_event_name: hook_event_name.clone(),
                session_id: Some(session_id.clone()),
                session_usage: session_usage
                    .clone()
                    .map(|usage| Checked::from_parsed(Some(usage)))
                    .into(),
                model: model.clone().map(Value::String).into(),
                effort: effort.clone().map(Value::String).into(),
                turn_id: skipped(turn_id),
                prompt_id: skipped(prompt_id),
                transcript_path: skipped(transcript_path),
                cwd: written(cwd),
                source: written(source),
                agent_id: written(agent_id),
                agent_type: skipped(agent_type),
                archive_only: archive_only.then_some(true),
                background_work: skipped_checked(background_work),
                composer: skipped_checked(composer),
            },
            tool: present(ToolPayload {
                tool_use_id: written(tool_use_id),
                tool_name: written(tool_name),
                tool_input: written(tool_input),
                tool_response: skipped(tool_response),
                error: skipped(error),
                is_interrupt: skipped(is_interrupt),
                is_error: skipped(is_error),
                duration_ms: skipped(duration_ms),
                parent_tool_use_id: skipped(parent_tool_use_id),
                tool_capture: skipped_checked(tool_capture),
            }),
            prompt: present(PromptPayload {
                prompt: written(prompt),
                prompt_sha256: skipped(prompt_sha256),
            }),
            message: present(MessagePayload {
                last_assistant_message: written(last_assistant_message),
                message: written(message),
                message_id: skipped(message_id),
                message_created_at_ms: skipped(message_created_at_ms),
                message_sha256: skipped(message_sha256),
                index: skipped(index),
                final_batch: skipped(final_batch),
                delta: skipped(delta),
                message_incomplete: message_incomplete.then_some(true),
                assistant_messages: (!assistant_messages.is_empty())
                    .then(|| Checked::from_parsed(assistant_messages.clone())),
                messages_omitted: messages_omitted.then_some(true),
            }),
            notification: present(NotificationPayload {
                notification_type: written(notification_type),
                pi_dialog_kind: skipped(pi_dialog_kind),
                permission_mode: written(permission_mode),
                approvals_reviewer: skipped(approvals_reviewer),
            }),
            evidence: ProviderEvidence {
                claude: present(ClaudeEvidence {
                    turn_complete: skipped(claude_turn_complete),
                    answered: skipped(claude_answered),
                    interrupted: skipped(claude_interrupted),
                    recovered_after: skipped(claude_recovered_after),
                    background: skipped(claude_background),
                    notifications: skipped_checked(claude_notifications),
                    permission: skipped_checked(claude_permission),
                }),
                agy: present(AgyEvidence {
                    hooks_ready: skipped(agy_hooks_ready),
                    turn_complete: skipped(agy_turn_complete),
                }),
                codex: present(CodexEvidence {
                    hooks_ready: skipped(codex_hooks_ready),
                }),
                muse: present(MuseEvidence {
                    hooks_ready: skipped(muse_hooks_ready),
                }),
            },
            unrecognised: Map::new(),
        }
    }
}

/// The flat hook a model reads as: what deserializing [`AgentHook::to_flat`] gives. Absent
/// and `null` read alike.
impl From<&AgentHook> for HookEvent {
    fn from(hook: &AgentHook) -> Self {
        let (tool, prompt) = (ToolPayload::default(), PromptPayload::default());
        let (message, notification) = (MessagePayload::default(), NotificationPayload::default());
        let (claude, agy) = (ClaudeEvidence::default(), AgyEvidence::default());
        let (codex, muse) = (CodexEvidence::default(), MuseEvidence::default());
        let envelope = &hook.envelope;
        let settings = hook.settings();
        let tool = hook.tool.as_ref().unwrap_or(&tool);
        let prompt = hook.prompt.as_ref().unwrap_or(&prompt);
        let message = hook.message.as_ref().unwrap_or(&message);
        let notification = hook.notification.as_ref().unwrap_or(&notification);
        let evidence = &hook.evidence;
        let claude = evidence.claude.as_ref().unwrap_or(&claude);
        let agy = evidence.agy.as_ref().unwrap_or(&agy);
        let codex = evidence.codex.as_ref().unwrap_or(&codex);
        let muse = evidence.muse.as_ref().unwrap_or(&muse);
        HookEvent {
            hook_event_name: envelope.hook_event_name.clone(),
            session_id: envelope.session_id.clone().unwrap_or_default(),
            session_usage: hook.session_usage().cloned(),
            model: settings.model,
            effort: settings.effort,
            turn_id: envelope.turn_id.get().cloned(),
            prompt_id: envelope.prompt_id.get().cloned(),
            transcript_path: envelope.transcript_path.get().cloned(),
            claude_turn_complete: claude.turn_complete.value(),
            claude_answered: claude.answered.value(),
            claude_interrupted: claude.interrupted.value(),
            claude_recovered_after: claude.recovered_after.get().cloned(),
            claude_background: claude.background.value(),
            claude_notifications: parsed(&claude.notifications),
            claude_permission: parsed(&claude.permission),
            agy_turn_complete: agy.turn_complete.value(),
            agy_hooks_ready: agy.hooks_ready.value(),
            prompt_sha256: prompt.prompt_sha256.get().cloned(),
            codex_hooks_ready: codex.hooks_ready.value(),
            muse_hooks_ready: muse.hooks_ready.value(),
            source: envelope.source.get().cloned(),
            cwd: envelope.cwd.get().cloned(),
            notification_type: notification.notification_type.get().cloned(),
            pi_dialog_kind: notification.pi_dialog_kind.get().cloned(),
            tool_use_id: tool.tool_use_id.get().cloned(),
            tool_name: tool.tool_name.get().cloned(),
            tool_input: tool.tool_input.get().cloned(),
            tool_response: tool.tool_response.get().cloned(),
            error: tool.error.get().cloned(),
            is_interrupt: tool.is_interrupt.value(),
            is_error: tool.is_error.value(),
            duration_ms: tool.duration_ms.value(),
            parent_tool_use_id: tool.parent_tool_use_id.get().cloned(),
            tool_capture: parsed(&tool.tool_capture),
            archive_only: hook.archive_only(),
            background_work: parsed(&envelope.background_work),
            composer: parsed(&envelope.composer),
            last_assistant_message: message.last_assistant_message.get().cloned(),
            message: message.message.get().cloned(),
            permission_mode: notification.permission_mode.get().cloned(),
            approvals_reviewer: notification.approvals_reviewer.get().cloned(),
            prompt: prompt.prompt.get().cloned(),
            agent_id: envelope.agent_id.get().cloned(),
            agent_type: envelope.agent_type.get().cloned(),
            message_id: message.message_id.get().cloned(),
            message_created_at_ms: message.message_created_at_ms.value(),
            message_sha256: message.message_sha256.get().cloned(),
            index: message.index.value(),
            final_batch: message.final_batch.value(),
            delta: message.delta.get().cloned(),
            message_incomplete: message.message_incomplete == Some(true),
            assistant_messages: message
                .assistant_messages
                .as_ref()
                .map(|messages| messages.parsed().clone())
                .unwrap_or_default(),
            messages_omitted: message.messages_omitted == Some(true),
        }
    }
}

/// A field the flat struct always serializes: `null` when unset.
fn written<T: Clone>(value: &Option<T>) -> HookField<T> {
    value.clone().map_or(HookField::Null, HookField::Set)
}

/// A field the flat struct skips when unset.
fn skipped<T: Clone>(value: &Option<T>) -> HookField<T> {
    value.clone().map_or(HookField::Absent, HookField::Set)
}

fn skipped_checked<T: Clone + Serialize>(value: &Option<T>) -> HookField<Checked<T>> {
    value.clone().map_or(HookField::Absent, |value| {
        HookField::Set(Checked::from_parsed(value))
    })
}

fn parsed<T: Clone>(field: &HookField<Checked<T>>) -> Option<T> {
    field.get().map(|checked| checked.parsed().clone())
}

#[cfg(test)]
#[path = "unit/flat_hook.rs"]
pub(crate) mod flat;

#[cfg(test)]
#[path = "unit/hook_wire_tests.rs"]
mod tests;
