//! A typed internal model of an agent hook, next to the flat [`HookEvent`](super::HookEvent).
//!
//! An [`AgentHook`] is a [`HookEnvelope`], the fields any event may carry, plus independent
//! optional payload sections: [`ToolPayload`], [`PromptPayload`], [`MessagePayload`],
//! [`NotificationPayload`], and one evidence type per provider in [`ProviderEvidence`].
//! Every key no section owns is kept verbatim in [`AgentHook::unrecognised`].
//!
//! The sections are independent rather than one enum chosen by the event's name, because
//! real hooks carry fields across families: `permission_mode` arrives on every event, tool
//! fields on a `PermissionRequest`, and a `Stop` can carry a prompt or a tool name. An event
//! whose name nothing recognises keeps every field the same way: its known keys stay typed
//! and the rest stay in `unrecognised`. No list of recognised names exists here;
//! [`hook_state`](super::hook_state) remains the one place that interprets names.
//!
//! # The lossless contract
//!
//! [`AgentHook::from_flat`] and [`AgentHook::to_flat`] convert between the model and the flat
//! hook JSON as a `serde_json::Map`. Flat → model → flat gives an equal JSON value, with one
//! deliberate exception: the input aliases `tool_call_id` and `isError` come out under
//! today's names, `tool_use_id` and `is_error`. Key order is not preserved; JSON value
//! equality ignores it, and the model writes no wire bytes.
//!
//! - Absent, explicit `null` and a value stay distinct through [`HookField`], for every field
//!   [`HookEvent`](super::HookEvent) holds as an `Option`, all of which accept `null`.
//! - The defaulted fields that reject `null` (`session_id`, `archive_only`,
//!   `message_incomplete`, `messages_omitted`, `assistant_messages`) are a plain `Option`:
//!   absent or present, including an explicit `false` or `[]`.
//! - Nested structured fields are [`Checked`]: the JSON value as it arrived, beside the type
//!   it was validated as. Their own serde drops unknown keys and writes defaults, so the
//!   original value is what is written back.
//!
//! # The acceptance boundary
//!
//! `from_flat` accepts exactly the JSON objects that deserializing a
//! [`HookEvent`](super::HookEvent) from the same `serde_json::Value` accepts. Each owned key
//! is validated as the type `HookEvent` declares for it. Both spellings of one aliased field
//! are rejected, as serde rejects a duplicate field.
//!
//! The boundary is stated for an already-parsed object, not for hook text. Parsing text into a
//! `Map` keeps the last of a repeated key, while today's ingress parses text straight into
//! `HookEvent`, which rejects a repeated known key as a duplicate field. A reader that moves
//! from `serde_json::from_str::<HookEvent>` to this model has to keep that rejection itself if
//! it wants the same events accepted.
//!
//! Rejections name the field and never quote its value: hook values are attacker-influenced
//! and may hold secrets.

use super::claude_notifications::Evidence as NotificationEvidence;
use super::claude_permissions::Sample as PermissionSample;
use super::tool_capture::ToolCapture;
use super::CapturedMessage;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

/// An optional hook field as it arrived: absent, explicitly `null`, or a value.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum HookField<T> {
    #[default]
    Absent,
    Null,
    Set(T),
}

impl<T> HookField<T> {
    /// The value, when there is one. Absent and `null` both read as `None`, as they do on
    /// [`HookEvent`](super::HookEvent).
    pub fn get(&self) -> Option<&T> {
        match self {
            HookField::Set(value) => Some(value),
            HookField::Absent | HookField::Null => None,
        }
    }

    pub fn is_absent(&self) -> bool {
        matches!(self, HookField::Absent)
    }

    pub fn is_null(&self) -> bool {
        matches!(self, HookField::Null)
    }
}

/// A nested structured value: the JSON as it arrived, and what it was validated as.
///
/// Built only by [`Checked::parse`], so the two always agree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Checked<T> {
    value: Value,
    parsed: T,
}

impl<T: DeserializeOwned> Checked<T> {
    pub fn parse(value: Value) -> Result<Self, serde_json::Error> {
        let parsed = serde_json::from_value(value.clone())?;
        Ok(Checked { value, parsed })
    }
}

impl<T> Checked<T> {
    /// The JSON as it arrived, which is what [`AgentHook::to_flat`] writes back.
    pub fn value(&self) -> &Value {
        &self.value
    }

    pub fn parsed(&self) -> &T {
        &self.parsed
    }
}

/// Why a flat hook is not a hook. Names the field, never its value.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum HookModelError {
    #[error("a flat hook must be a JSON object")]
    NotAnObject,
    #[error("hook field `{0}` is missing")]
    Missing(&'static str),
    #[error("hook field `{field}` is given twice, also as `{alias}`")]
    Duplicate {
        field: &'static str,
        alias: &'static str,
    },
    #[error("hook field `{0}` has the wrong type")]
    Invalid(&'static str),
}

/// The fields every event may carry: identity, and the event-wide `archive_only` disposition.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HookEnvelope {
    pub hook_event_name: String,
    pub session_id: Option<String>,
    pub turn_id: HookField<String>,
    pub prompt_id: HookField<String>,
    pub transcript_path: HookField<String>,
    pub cwd: HookField<String>,
    pub source: HookField<String>,
    pub agent_id: HookField<String>,
    pub agent_type: HookField<String>,
    pub archive_only: Option<bool>,
}

/// One tool call: its identity, arguments, result and the archive's capture of it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ToolPayload {
    /// Read from `tool_use_id` or its alias `tool_call_id`; written as `tool_use_id`.
    pub tool_use_id: HookField<String>,
    pub tool_name: HookField<String>,
    pub tool_input: HookField<Value>,
    pub tool_response: HookField<Value>,
    pub error: HookField<Value>,
    pub is_interrupt: HookField<bool>,
    /// Read from `is_error` or its alias `isError`; written as `is_error`.
    pub is_error: HookField<bool>,
    pub duration_ms: HookField<u64>,
    pub parent_tool_use_id: HookField<String>,
    pub tool_capture: HookField<Checked<ToolCapture>>,
}

/// What the user asked for, and the hash taken of it before pruning.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PromptPayload {
    pub prompt: HookField<String>,
    pub prompt_sha256: HookField<String>,
}

/// The agent's words: final messages, notification text and streaming batches.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MessagePayload {
    pub last_assistant_message: HookField<String>,
    pub message: HookField<String>,
    pub message_id: HookField<String>,
    pub index: HookField<u64>,
    /// The wire's `final`.
    pub final_batch: HookField<bool>,
    pub delta: HookField<String>,
    pub message_incomplete: Option<bool>,
    pub assistant_messages: Option<Checked<Vec<CapturedMessage>>>,
    pub messages_omitted: Option<bool>,
}

/// What kind of notification or prompt this is, and the permission regime around it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NotificationPayload {
    pub notification_type: HookField<String>,
    pub pi_dialog_kind: HookField<String>,
    pub permission_mode: HookField<String>,
    pub approvals_reviewer: HookField<String>,
}

/// Claude's host-side evidence, under the seven `_yinz_claude_*` names.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClaudeEvidence {
    pub turn_complete: HookField<bool>,
    pub answered: HookField<bool>,
    pub interrupted: HookField<bool>,
    pub recovered_after: HookField<String>,
    pub background: HookField<bool>,
    pub notifications: HookField<Checked<NotificationEvidence>>,
    pub permission: HookField<Checked<PermissionSample>>,
}

/// Antigravity's host-side turn confirmation, `_yinz_agy_turn_complete`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AgyEvidence {
    pub turn_complete: HookField<bool>,
}

/// The Codex bridge's readiness announcement, `_yinz_codex_hooks_ready`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CodexEvidence {
    pub hooks_ready: HookField<bool>,
}

/// The Muse launcher's hook verification, `_yinz_muse_hooks_ready`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MuseEvidence {
    pub hooks_ready: HookField<bool>,
}

/// Each provider's evidence, present when any of its keys arrived.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProviderEvidence {
    pub claude: Option<ClaudeEvidence>,
    pub agy: Option<AgyEvidence>,
    pub codex: Option<CodexEvidence>,
    pub muse: Option<MuseEvidence>,
}

/// An agent hook: its envelope, the payload sections that arrived, and every other key.
///
/// A section is `Some` when at least one of its keys arrived, even as `null`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AgentHook {
    pub envelope: HookEnvelope,
    pub tool: Option<ToolPayload>,
    pub prompt: Option<PromptPayload>,
    pub message: Option<MessagePayload>,
    pub notification: Option<NotificationPayload>,
    pub evidence: ProviderEvidence,
    /// Every key no section owns, as it arrived. [`AgentHook::from_flat`] never puts an
    /// owned key or an alias spelling here; on a collision in a hook built by hand,
    /// [`AgentHook::to_flat`] keeps the section's value.
    pub unrecognised: Map<String, Value>,
}

/// Input spellings and the field each one names: `(field, alias)`.
const ALIASES: [(&str, &str); 2] = [("tool_use_id", "tool_call_id"), ("is_error", "isError")];

impl AgentHook {
    /// The model of a flat hook. See the [module docs](self) for what is accepted.
    pub fn from_flat(mut flat: Map<String, Value>) -> Result<AgentHook, HookModelError> {
        for (field, alias) in ALIASES {
            if let Some(value) = flat.shift_remove(alias) {
                if flat.contains_key(field) {
                    return Err(HookModelError::Duplicate { field, alias });
                }
                flat.insert(field.to_owned(), value);
            }
        }
        let mut fields = Fields(flat);
        let envelope = HookEnvelope {
            hook_event_name: fields.required("hook_event_name")?,
            session_id: fields.non_null("session_id")?,
            turn_id: fields.nullable("turn_id")?,
            prompt_id: fields.nullable("prompt_id")?,
            transcript_path: fields.nullable("transcript_path")?,
            cwd: fields.nullable("cwd")?,
            source: fields.nullable("source")?,
            agent_id: fields.nullable("agent_id")?,
            agent_type: fields.nullable("agent_type")?,
            archive_only: fields.non_null("archive_only")?,
        };
        let tool = present(ToolPayload {
            tool_use_id: fields.nullable("tool_use_id")?,
            tool_name: fields.nullable("tool_name")?,
            tool_input: fields.nullable("tool_input")?,
            tool_response: fields.nullable("tool_response")?,
            error: fields.nullable("error")?,
            is_interrupt: fields.nullable("is_interrupt")?,
            is_error: fields.nullable("is_error")?,
            duration_ms: fields.nullable("duration_ms")?,
            parent_tool_use_id: fields.nullable("parent_tool_use_id")?,
            tool_capture: fields.nullable_checked("tool_capture")?,
        });
        let prompt = present(PromptPayload {
            prompt: fields.nullable("prompt")?,
            prompt_sha256: fields.nullable("prompt_sha256")?,
        });
        let message = present(MessagePayload {
            last_assistant_message: fields.nullable("last_assistant_message")?,
            message: fields.nullable("message")?,
            message_id: fields.nullable("message_id")?,
            index: fields.nullable("index")?,
            final_batch: fields.nullable("final")?,
            delta: fields.nullable("delta")?,
            message_incomplete: fields.non_null("message_incomplete")?,
            assistant_messages: fields.non_null_checked("assistant_messages")?,
            messages_omitted: fields.non_null("messages_omitted")?,
        });
        let notification = present(NotificationPayload {
            notification_type: fields.nullable("notification_type")?,
            pi_dialog_kind: fields.nullable("pi_dialog_kind")?,
            permission_mode: fields.nullable("permission_mode")?,
            approvals_reviewer: fields.nullable("approvals_reviewer")?,
        });
        let evidence = ProviderEvidence {
            claude: present(ClaudeEvidence {
                turn_complete: fields.nullable("_yinz_claude_turn_complete")?,
                answered: fields.nullable("_yinz_claude_answered")?,
                interrupted: fields.nullable("_yinz_claude_interrupted")?,
                recovered_after: fields.nullable("_yinz_claude_recovered_after")?,
                background: fields.nullable("_yinz_claude_background")?,
                notifications: fields.nullable_checked("_yinz_claude_notifications")?,
                permission: fields.nullable_checked("_yinz_claude_permission")?,
            }),
            agy: present(AgyEvidence {
                turn_complete: fields.nullable("_yinz_agy_turn_complete")?,
            }),
            codex: present(CodexEvidence {
                hooks_ready: fields.nullable("_yinz_codex_hooks_ready")?,
            }),
            muse: present(MuseEvidence {
                hooks_ready: fields.nullable("_yinz_muse_hooks_ready")?,
            }),
        };
        Ok(AgentHook {
            envelope,
            tool,
            prompt,
            message,
            notification,
            evidence,
            unrecognised: fields.0,
        })
    }

    /// The flat hook JSON, under today's output names. See the [module docs](self).
    pub fn to_flat(&self) -> Map<String, Value> {
        let mut flat = Map::new();
        self.envelope.write(&mut flat);
        if let Some(tool) = &self.tool {
            tool.write(&mut flat);
        }
        if let Some(prompt) = &self.prompt {
            prompt.write(&mut flat);
        }
        if let Some(message) = &self.message {
            message.write(&mut flat);
        }
        if let Some(notification) = &self.notification {
            notification.write(&mut flat);
        }
        let evidence = &self.evidence;
        if let Some(claude) = &evidence.claude {
            claude.write(&mut flat);
        }
        if let Some(agy) = &evidence.agy {
            agy.write(&mut flat);
        }
        if let Some(codex) = &evidence.codex {
            codex.write(&mut flat);
        }
        if let Some(muse) = &evidence.muse {
            muse.write(&mut flat);
        }
        for (key, value) in &self.unrecognised {
            flat.entry(key.clone()).or_insert_with(|| value.clone());
        }
        flat
    }
}

impl TryFrom<Value> for AgentHook {
    type Error = HookModelError;

    fn try_from(value: Value) -> Result<Self, Self::Error> {
        match value {
            Value::Object(flat) => AgentHook::from_flat(flat),
            _ => Err(HookModelError::NotAnObject),
        }
    }
}

impl HookEnvelope {
    fn write(&self, flat: &mut Map<String, Value>) {
        flat.insert(
            "hook_event_name".to_owned(),
            Value::String(self.hook_event_name.clone()),
        );
        put_option(flat, "session_id", &self.session_id);
        put(flat, "turn_id", &self.turn_id);
        put(flat, "prompt_id", &self.prompt_id);
        put(flat, "transcript_path", &self.transcript_path);
        put(flat, "cwd", &self.cwd);
        put(flat, "source", &self.source);
        put(flat, "agent_id", &self.agent_id);
        put(flat, "agent_type", &self.agent_type);
        put_option(flat, "archive_only", &self.archive_only);
    }
}

impl ToolPayload {
    fn write(&self, flat: &mut Map<String, Value>) {
        put(flat, "tool_use_id", &self.tool_use_id);
        put(flat, "tool_name", &self.tool_name);
        put(flat, "tool_input", &self.tool_input);
        put(flat, "tool_response", &self.tool_response);
        put(flat, "error", &self.error);
        put(flat, "is_interrupt", &self.is_interrupt);
        put(flat, "is_error", &self.is_error);
        put(flat, "duration_ms", &self.duration_ms);
        put(flat, "parent_tool_use_id", &self.parent_tool_use_id);
        put_checked(flat, "tool_capture", &self.tool_capture);
    }
}

impl PromptPayload {
    fn write(&self, flat: &mut Map<String, Value>) {
        put(flat, "prompt", &self.prompt);
        put(flat, "prompt_sha256", &self.prompt_sha256);
    }
}

impl MessagePayload {
    fn write(&self, flat: &mut Map<String, Value>) {
        put(flat, "last_assistant_message", &self.last_assistant_message);
        put(flat, "message", &self.message);
        put(flat, "message_id", &self.message_id);
        put(flat, "index", &self.index);
        put(flat, "final", &self.final_batch);
        put(flat, "delta", &self.delta);
        put_option(flat, "message_incomplete", &self.message_incomplete);
        if let Some(messages) = &self.assistant_messages {
            flat.insert("assistant_messages".to_owned(), messages.value().clone());
        }
        put_option(flat, "messages_omitted", &self.messages_omitted);
    }
}

impl NotificationPayload {
    fn write(&self, flat: &mut Map<String, Value>) {
        put(flat, "notification_type", &self.notification_type);
        put(flat, "pi_dialog_kind", &self.pi_dialog_kind);
        put(flat, "permission_mode", &self.permission_mode);
        put(flat, "approvals_reviewer", &self.approvals_reviewer);
    }
}

impl ClaudeEvidence {
    fn write(&self, flat: &mut Map<String, Value>) {
        put(flat, "_yinz_claude_turn_complete", &self.turn_complete);
        put(flat, "_yinz_claude_answered", &self.answered);
        put(flat, "_yinz_claude_interrupted", &self.interrupted);
        put(flat, "_yinz_claude_recovered_after", &self.recovered_after);
        put(flat, "_yinz_claude_background", &self.background);
        put_checked(flat, "_yinz_claude_notifications", &self.notifications);
        put_checked(flat, "_yinz_claude_permission", &self.permission);
    }
}

impl AgyEvidence {
    fn write(&self, flat: &mut Map<String, Value>) {
        put(flat, "_yinz_agy_turn_complete", &self.turn_complete);
    }
}

impl CodexEvidence {
    fn write(&self, flat: &mut Map<String, Value>) {
        put(flat, "_yinz_codex_hooks_ready", &self.hooks_ready);
    }
}

impl MuseEvidence {
    fn write(&self, flat: &mut Map<String, Value>) {
        put(flat, "_yinz_muse_hooks_ready", &self.hooks_ready);
    }
}

/// The section, unless none of its keys arrived.
fn present<T: Default + PartialEq>(section: T) -> Option<T> {
    (section != T::default()).then_some(section)
}

/// The keys of a flat hook not yet taken by a section. Each read validates the value as
/// the type [`HookEvent`](super::HookEvent) declares for that key.
struct Fields(Map<String, Value>);

impl Fields {
    fn required<T: DeserializeOwned>(&mut self, key: &'static str) -> Result<T, HookModelError> {
        let value = self
            .0
            .shift_remove(key)
            .ok_or(HookModelError::Missing(key))?;
        serde_json::from_value(value).map_err(|_| HookModelError::Invalid(key))
    }

    /// A defaulted field that rejects `null`, as `String`, `bool` and `Vec` do.
    fn non_null<T: DeserializeOwned>(
        &mut self,
        key: &'static str,
    ) -> Result<Option<T>, HookModelError> {
        self.0
            .shift_remove(key)
            .map(|value| serde_json::from_value(value).map_err(|_| HookModelError::Invalid(key)))
            .transpose()
    }

    fn non_null_checked<T: DeserializeOwned>(
        &mut self,
        key: &'static str,
    ) -> Result<Option<Checked<T>>, HookModelError> {
        self.0
            .shift_remove(key)
            .map(|value| Checked::parse(value).map_err(|_| HookModelError::Invalid(key)))
            .transpose()
    }

    /// An `Option` field, which reads `null` as `None`.
    fn nullable<T: DeserializeOwned>(
        &mut self,
        key: &'static str,
    ) -> Result<HookField<T>, HookModelError> {
        match self.0.shift_remove(key) {
            None => Ok(HookField::Absent),
            Some(Value::Null) => Ok(HookField::Null),
            Some(value) => serde_json::from_value(value)
                .map(HookField::Set)
                .map_err(|_| HookModelError::Invalid(key)),
        }
    }

    fn nullable_checked<T: DeserializeOwned>(
        &mut self,
        key: &'static str,
    ) -> Result<HookField<Checked<T>>, HookModelError> {
        match self.0.shift_remove(key) {
            None => Ok(HookField::Absent),
            Some(Value::Null) => Ok(HookField::Null),
            Some(value) => Checked::parse(value)
                .map(HookField::Set)
                .map_err(|_| HookModelError::Invalid(key)),
        }
    }
}

fn put<T: Clone + Into<Value>>(flat: &mut Map<String, Value>, key: &str, field: &HookField<T>) {
    match field {
        HookField::Absent => {},
        HookField::Null => {
            flat.insert(key.to_owned(), Value::Null);
        },
        HookField::Set(value) => {
            flat.insert(key.to_owned(), value.clone().into());
        },
    }
}

fn put_checked<T>(flat: &mut Map<String, Value>, key: &str, field: &HookField<Checked<T>>) {
    match field {
        HookField::Absent => {},
        HookField::Null => {
            flat.insert(key.to_owned(), Value::Null);
        },
        HookField::Set(checked) => {
            flat.insert(key.to_owned(), checked.value().clone());
        },
    }
}

fn put_option<T: Clone + Into<Value>>(flat: &mut Map<String, Value>, key: &str, value: &Option<T>) {
    if let Some(value) = value {
        flat.insert(key.to_owned(), value.clone().into());
    }
}

#[cfg(test)]
#[path = "unit/hook_model_tests.rs"]
mod tests;
