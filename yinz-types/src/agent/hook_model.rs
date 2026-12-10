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
//! and the rest stay in `unrecognised`. No list of recognised names exists here.
//!
//! # Interpretation
//!
//! Hooks are interpreted from this model. The readers are `AgentHook` methods defined in
//! `hooks.rs`, which stays the one place hook names are interpreted:
//! [`state_for`](AgentHook::state_for), [`detail_for`](AgentHook::detail_for),
//! [`waiting_detail`](AgentHook::waiting_detail), [`outcome`](AgentHook::outcome) and the
//! rest, and [`pruned_to`](AgentHook::pruned_to). The `&HookEvent` functions and methods
//! callers use, such as [`hook_state_for`](super::hook_state_for), convert the event with
//! `From<&HookEvent>` and delegate. Pruned output is converted back to
//! [`HookEvent`](super::HookEvent) and serialized by it, so broadcast bytes keep `HookEvent`'s
//! key order and explicit nulls.
//!
//! # The lossless contract
//!
//! [`AgentHook::from_flat`] and [`AgentHook::to_flat`] convert between the model and the flat
//! hook JSON as a `serde_json::Map`. Flat → model → flat gives an equal JSON value, with one
//! deliberate exception: the input aliases `tool_call_id` and `isError` come out under
//! today's names, `tool_use_id` and `is_error`. Key order is not preserved; JSON value
//! equality ignores it. `to_flat` writes no wire bytes: everything sent on is serialized by
//! `HookEvent`.
//!
//! - Absent, explicit `null` and a value stay distinct through [`HookField`], for every field
//!   [`HookEvent`](super::HookEvent) holds as an `Option`, all of which accept `null`.
//! - The defaulted fields that reject `null` (`session_id`, `archive_only`,
//!   `message_incomplete`, `messages_omitted`, `assistant_messages`) are a plain `Option`:
//!   absent or present, including an explicit `false` or `[]`.
//! - Nested structured fields are [`Checked`]: a JSON value beside the type it was validated
//!   as. From flat JSON the value is the one that arrived, because the type's own serde drops
//!   unknown keys and writes defaults, and the original is what is written back. A hook
//!   converted from a `HookEvent` or pruned holds the typed value's serialization instead.
//!
//! # Conversion from `HookEvent`
//!
//! `From<&HookEvent>` builds the model of the JSON `HookEvent` serializes to, without a JSON
//! round trip: the eleven `Option` fields `HookEvent` always writes are [`HookField::Null`]
//! when unset, `session_id` is always present, and the defaulted flags are present only when
//! `true`. `From<&AgentHook>` for `HookEvent` reads values, treating absent and `null` alike.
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
use serde::Serialize;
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

impl<T: Copy> HookField<T> {
    /// The value, with absent and `null` both `None`.
    pub fn value(&self) -> Option<T> {
        self.get().copied()
    }
}

impl HookField<String> {
    /// The text, with absent and `null` both `None`.
    pub fn as_str(&self) -> Option<&str> {
        self.get().map(String::as_str)
    }
}

/// A nested structured value: its JSON, and what it was validated as.
///
/// Built by [`Checked::parse`] from the JSON as it arrived, or by [`Checked::from_parsed`]
/// from a typed value and its serialization. Either way the two agree.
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

impl<T: Serialize> Checked<T> {
    /// A typed value beside its own serialization, as a converted or pruned hook holds it.
    pub fn from_parsed(parsed: T) -> Self {
        // These are derive(Serialize) structs with String keys, which cannot fail to serialize.
        let value = serde_json::to_value(&parsed).expect("nested hook values serialize");
        Checked { value, parsed }
    }
}

impl<T> Checked<T> {
    /// The JSON [`AgentHook::to_flat`] writes back: as it arrived for a hook read from flat
    /// JSON, the typed value's serialization for one built by [`Checked::from_parsed`].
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

/// Reads for interpreters. Absent and `null` read alike, as they do on
/// [`HookEvent`](super::HookEvent); so do a missing `session_id` and an empty one, and a missing
/// `archive_only` and `false`.
impl AgentHook {
    pub fn hook_event_name(&self) -> &str {
        &self.envelope.hook_event_name
    }

    /// `""` when the hook carries none.
    pub fn session_id(&self) -> &str {
        self.envelope.session_id.as_deref().unwrap_or_default()
    }

    pub fn archive_only(&self) -> bool {
        self.envelope.archive_only == Some(true)
    }

    pub fn turn_id(&self) -> Option<&str> {
        self.envelope.turn_id.as_str()
    }

    pub fn prompt_id(&self) -> Option<&str> {
        self.envelope.prompt_id.as_str()
    }

    pub fn cwd(&self) -> Option<&str> {
        self.envelope.cwd.as_str()
    }

    pub fn source(&self) -> Option<&str> {
        self.envelope.source.as_str()
    }

    pub fn agent_id(&self) -> Option<&str> {
        self.envelope.agent_id.as_str()
    }

    pub fn tool_name(&self) -> Option<&str> {
        self.tool.as_ref()?.tool_name.as_str()
    }

    pub fn tool_input(&self) -> Option<&Value> {
        self.tool.as_ref()?.tool_input.get()
    }

    /// The prompt's text, on a `UserPromptSubmit`.
    pub fn prompt_text(&self) -> Option<&str> {
        self.prompt.as_ref()?.prompt.as_str()
    }

    pub fn prompt_sha256(&self) -> Option<&str> {
        self.prompt.as_ref()?.prompt_sha256.as_str()
    }

    /// The `message` field: a notification's text or an elicitation's question.
    pub fn message_text(&self) -> Option<&str> {
        self.message.as_ref()?.message.as_str()
    }

    pub fn last_assistant_message(&self) -> Option<&str> {
        self.message.as_ref()?.last_assistant_message.as_str()
    }

    pub fn notification_type(&self) -> Option<&str> {
        self.notification.as_ref()?.notification_type.as_str()
    }

    pub fn pi_dialog_kind(&self) -> Option<&str> {
        self.notification.as_ref()?.pi_dialog_kind.as_str()
    }

    pub fn permission_mode(&self) -> Option<&str> {
        self.notification.as_ref()?.permission_mode.as_str()
    }

    pub fn approvals_reviewer(&self) -> Option<&str> {
        self.notification.as_ref()?.approvals_reviewer.as_str()
    }

    pub fn claude(&self) -> Option<&ClaudeEvidence> {
        self.evidence.claude.as_ref()
    }

    pub fn agy(&self) -> Option<&AgyEvidence> {
        self.evidence.agy.as_ref()
    }
}

/// The model of the JSON `HookEvent` serializes to. See the [module docs](self).
impl From<&super::HookEvent> for AgentHook {
    fn from(event: &super::HookEvent) -> Self {
        // Destructured without `..`, so a field added to `HookEvent` stops this from compiling
        // until it is given an owner here.
        let super::HookEvent {
            hook_event_name,
            session_id,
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
            last_assistant_message,
            message,
            permission_mode,
            approvals_reviewer,
            prompt,
            agent_id,
            agent_type,
            message_id,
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
                turn_id: skipped(turn_id),
                prompt_id: skipped(prompt_id),
                transcript_path: skipped(transcript_path),
                cwd: written(cwd),
                source: written(source),
                agent_id: written(agent_id),
                agent_type: skipped(agent_type),
                archive_only: archive_only.then_some(true),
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

/// The `HookEvent` a model reads as: what deserializing [`AgentHook::to_flat`] gives.
impl From<&AgentHook> for super::HookEvent {
    fn from(hook: &AgentHook) -> Self {
        let (tool, prompt) = (ToolPayload::default(), PromptPayload::default());
        let (message, notification) = (MessagePayload::default(), NotificationPayload::default());
        let (claude, agy) = (ClaudeEvidence::default(), AgyEvidence::default());
        let (codex, muse) = (CodexEvidence::default(), MuseEvidence::default());
        let envelope = &hook.envelope;
        let tool = hook.tool.as_ref().unwrap_or(&tool);
        let prompt = hook.prompt.as_ref().unwrap_or(&prompt);
        let message = hook.message.as_ref().unwrap_or(&message);
        let notification = hook.notification.as_ref().unwrap_or(&notification);
        let evidence = &hook.evidence;
        let claude = evidence.claude.as_ref().unwrap_or(&claude);
        let agy = evidence.agy.as_ref().unwrap_or(&agy);
        let codex = evidence.codex.as_ref().unwrap_or(&codex);
        let muse = evidence.muse.as_ref().unwrap_or(&muse);
        super::HookEvent {
            hook_event_name: envelope.hook_event_name.clone(),
            session_id: envelope.session_id.clone().unwrap_or_default(),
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
            last_assistant_message: message.last_assistant_message.get().cloned(),
            message: message.message.get().cloned(),
            permission_mode: notification.permission_mode.get().cloned(),
            approvals_reviewer: notification.approvals_reviewer.get().cloned(),
            prompt: prompt.prompt.get().cloned(),
            agent_id: envelope.agent_id.get().cloned(),
            agent_type: envelope.agent_type.get().cloned(),
            message_id: message.message_id.get().cloned(),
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

/// A field `HookEvent` always serializes: `null` when unset.
fn written<T: Clone>(value: &Option<T>) -> HookField<T> {
    value.clone().map_or(HookField::Null, HookField::Set)
}

/// A field `HookEvent` skips when unset.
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
pub(super) fn present<T: Default + PartialEq>(section: T) -> Option<T> {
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
