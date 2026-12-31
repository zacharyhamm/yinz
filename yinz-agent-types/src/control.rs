//! Direct CLI control contracts and correlation of one submitted prompt with its hooks.

use super::{
    hook_model::AgentHook, provider::AgentInput, AgentEvent, AgentInfo, AgentSpawnSpec, AgentState,
    SpawnedAgent,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    borrow::Cow,
    collections::{HashMap, VecDeque},
    path::PathBuf,
};
use yinz_core::{keys::KeyWithModifier, pane_id::PaneId};

pub const MAX_PROMPT_BYTES: usize = 1024 * 1024;
pub const MAX_TIMEOUT_MS: u64 = 86_400_000;

pub fn validate_submission_id(value: &str) -> Result<(), &'static str> {
    if value.is_empty()
        || value.len() > 128
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
    {
        Err("submission ID must be 1 to 128 ASCII letters, digits, '.', '_' or '-'")
    } else {
        Ok(())
    }
}

/// Initial placement only; project selection and later pane moves remain independent.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentPlacement {
    #[default]
    Automatic,
    Tab(yinz_core::internal_ids::TabId),
    NewTab(Option<String>),
    Suppressed(Option<yinz_core::internal_ids::TabId>),
    ControllerStack(PaneId),
    NewTabInGroup(u32),
    ControllerRef {
        reference: yinz_core::internal_ids::SupervisorId,
        stack: bool,
    },
    NewTabGroup,
}

impl AgentPlacement {
    pub fn validate(&self) -> Result<(), &'static str> {
        if matches!(self, Self::ControllerStack(PaneId::Plugin(_))) {
            return Err("stack controller must be a terminal pane");
        }
        if let Self::NewTab(Some(name)) = self
            && (name.trim().is_empty() || name.chars().any(char::is_control))
        {
            return Err("new tab name must be nonblank and contain no control characters");
        }
        Ok(())
    }

    /// Normalize the flat launch-file fields before sending the typed request.
    pub fn from_launch_fields(
        tab: &serde_json::Value,
        new_tab: &serde_json::Value,
        suppressed: &serde_json::Value,
    ) -> Result<Self, &'static str> {
        let existing =
            if tab.is_null() {
                None
            } else {
                Some(tab.as_u64().and_then(|id| usize::try_from(id).ok()).ok_or(
                    "tab must be a nonnegative stable numeric ID (names are not supported)",
                )?)
            };
        let new = match new_tab {
            serde_json::Value::Null | serde_json::Value::Bool(false) => None,
            serde_json::Value::Bool(true) => Some(None),
            serde_json::Value::String(name) => Some(Some(name.clone())),
            _ => return Err("new_tab must be true, false, null, or a tab name"),
        };
        let suppressed = match suppressed {
            serde_json::Value::Null | serde_json::Value::Bool(false) => false,
            serde_json::Value::Bool(true) => true,
            _ => return Err("suppressed must be true, false, or null"),
        };
        if suppressed {
            if new.is_some() {
                return Err("suppressed and new_tab are mutually exclusive");
            }
            return Ok(Self::Suppressed(
                existing.map(yinz_core::internal_ids::TabId::new),
            ));
        }
        let placement = match (existing, new) {
            (Some(_), Some(_)) => return Err("tab and new_tab are mutually exclusive"),
            (Some(id), None) => Self::Tab(yinz_core::internal_ids::TabId::new(id)),
            (None, Some(name)) => Self::NewTab(name),
            (None, None) => Self::Automatic,
        };
        placement.validate()?;
        Ok(placement)
    }
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, strum_macros::EnumString)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
pub enum AgentRestartSession {
    Resume,
    Fresh,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RestartedAgent {
    pub pane_id: PaneId,
    pub session_id: Option<String>,
    pub command: Vec<String>,
}

/// Exact controller identity sampled and checked on the screen thread.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloseoutFence {
    pub server_instance: String,
    #[serde(with = "pane_string")]
    pub pane_id: PaneId,
    pub provider: String,
    pub conversation: String,
    pub input_revision: u64,
    pub turn: String,
}

/// The stable part of a controller snapshot. Input is guarded by the specific yield.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ControllerTarget {
    pub server_instance: String,
    #[serde(with = "pane_string")]
    pub pane_id: PaneId,
    pub provider: String,
    pub conversation: String,
    pub turn: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ControllerYield {
    Question { token: String },
    Completion { input_revision: u64 },
}

pub const CLOSEOUT_CAPABILITY: &str = "agent-controller-closeout-v1";

/// Keyboard bytes, a mode-sensitive physical key, or encoded xterm mouse reports.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged, deny_unknown_fields)]
pub enum WebTerminalInput {
    Bytes(String),
    Key(KeyWithModifier),
    Mouse { mouse: String },
}

impl WebTerminalInput {
    pub fn validate(&self) -> Result<(), &'static str> {
        use yinz_core::keys::BareKey;
        match self {
            Self::Bytes(data) | Self::Mouse { mouse: data }
                if data.is_empty() || data.len() > 32768 =>
            {
                Err("terminal input exceeds batch limit")
            },
            Self::Key(key)
                if matches!(key.bare_key, BareKey::Char(c) if c.is_control())
                    || matches!(key.bare_key, BareKey::F(0 | 25..)) =>
            {
                Err("invalid terminal key")
            },
            _ => Ok(()),
        }
    }
}

/// Longest `WebAgentAction::TerminalWait` hold, below every web control timeout.
pub const MAX_TERMINAL_WAIT_MS: u32 = 20_000;

/// Closed web control surface. A distinct wire variant fails closed on older peers.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum WebAgentAction {
    Prompt {
        text: String,
        submission_id: String,
    },
    Read {
        lines: usize,
    },
    SendKeys {
        keys: Vec<String>,
    },
    Terminal {
        after: Option<String>,
    },
    TerminalInput {
        data: WebTerminalInput,
    },
    /// Like `Terminal`, but the owning screen holds the read for up to `wait_ms`
    /// until the pane has output past `after`, and then replies with the delta.
    /// A timed-out read replies with an empty delta.
    TerminalWait {
        after: Option<String>,
        wait_ms: u32,
    },
    /// Check the live agent on the owning Screen, even when its pane is hidden.
    /// Accepted only under WebPeerGuarded.
    VerifyIdentity,
    /// Like VerifyIdentity, but also require a selectable, unsuppressed pane.
    VerifyFocus,
    QuestionOwner {
        run: String,
    },
    SubmissionStatus {
        submission_id: String,
    },
    /// Drop one unconfirmed prompt claim; accepted only by the owning screen.
    DiscardUnconfirmed {
        submission_id: String,
    },
}

pub const WEB_KEYS: &[&str] = &[
    "esc",
    "enter",
    "tab",
    "up",
    "down",
    "left",
    "right",
    "backspace",
    "y",
    "n",
    "1",
    "2",
    "3",
    "4",
    "5",
    "6",
    "7",
    "8",
    "9",
];

pub fn valid_web_identity(value: &str) -> bool {
    !value.trim().is_empty() && !value.chars().any(char::is_control)
}

/// Check the canonical v4 UUID written by Screen.
pub fn valid_web_peer_instance(value: &str) -> bool {
    value.len() == 36
        && value.bytes().enumerate().all(|(index, byte)| match index {
            8 | 13 | 18 | 23 => byte == b'-',
            14 => byte == b'4',
            19 => matches!(byte, b'8' | b'9' | b'a' | b'b'),
            _ => matches!(byte, b'0'..=b'9' | b'a'..=b'f'),
        })
}

pub const PEER_DETAIL_PREFIX: &str = "peer-detail:";

pub fn peer_web_detail_id(instance: &str, pane: PaneId, agent: &AgentInfo) -> String {
    let pane = pane.to_string();
    let mut hash = Sha256::new();
    hash.update(b"yinz:web-peer:v1\0");
    // Length-prefix each member and distinguish an absent conversation from a string.
    for member in [
        Some(instance),
        Some(pane.as_str()),
        Some(agent.kind.as_str()),
        agent.session_id.as_deref(),
    ] {
        match member {
            Some(value) => {
                hash.update([1]);
                hash.update((value.len() as u64).to_be_bytes());
                hash.update(value.as_bytes());
            },
            None => hash.update([0]),
        }
    }
    let hex: String = hash
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!("{PEER_DETAIL_PREFIX}v1:{hex}")
}

fn validate_web_submission_id(id: &str) -> Result<(), &'static str> {
    if id.len() > 64 || validate_submission_id(id).is_err() {
        return Err("submission ID must be 1 to 64 ASCII letters, digits, '.', '_' or '-'");
    }
    Ok(())
}

impl WebAgentAction {
    pub fn validate(&self) -> Result<(), &'static str> {
        match self {
            Self::Prompt {
                text,
                submission_id,
            } => {
                if text.trim().is_empty()
                    || text.len() > 32 * 1024
                    || text
                        .chars()
                        .any(|ch| ch.is_control() && !matches!(ch, '\n' | '\t'))
                {
                    return Err("prompt must be nonblank, at most 32 KiB, and contain no controls except newline/tab");
                }
                validate_web_submission_id(submission_id)
            },
            Self::SubmissionStatus { submission_id }
            | Self::DiscardUnconfirmed { submission_id } => {
                validate_web_submission_id(submission_id)
            },
            Self::Terminal {
                after: Some(cursor),
            }
            | Self::TerminalWait {
                after: Some(cursor),
                ..
            } if cursor.len() > 64 => Err("invalid terminal cursor"),
            Self::TerminalWait { wait_ms, .. } if !(1..=MAX_TERMINAL_WAIT_MS).contains(wait_ms) => {
                Err("terminal wait must be 1 to 20000 ms")
            },
            Self::TerminalInput { data } => data.validate(),
            Self::Read { lines } if !(1..=200).contains(lines) => Err("lines must be 1 to 200"),
            Self::SendKeys { keys }
                if keys.is_empty()
                    || keys.len() > 8
                    || keys.iter().any(|key| !WEB_KEYS.contains(&key.as_str())) =>
            {
                Err("keys must contain 1 to 8 allowlisted keys")
            },
            _ => Ok(()),
        }
    }

    pub fn submission_id(&self) -> Option<&str> {
        match self {
            Self::Prompt { submission_id, .. }
            | Self::SubmissionStatus { submission_id }
            | Self::DiscardUnconfirmed { submission_id } => Some(submission_id),
            _ => None,
        }
    }

    pub fn lower(self, pane_id: PaneId, session_id: String) -> Result<AgentRequest, String> {
        self.validate().map_err(str::to_owned)?;
        Ok(match self {
            Self::Terminal { .. } | Self::TerminalWait { .. } | Self::TerminalInput { .. } => {
                return Err("Terminal access requires an owning screen guard".into())
            },
            Self::SubmissionStatus { .. } => {
                return Err("Submission lookup requires an owning screen guard".into())
            },
            Self::DiscardUnconfirmed { .. } => {
                return Err("Discarding a submission requires an owning screen guard".into())
            },
            Self::QuestionOwner { .. } => {
                return Err("Question requires an owning screen guard".into())
            },
            Self::VerifyIdentity => {
                return Err("Identity verification requires a peer instance guard".into())
            },
            Self::VerifyFocus => {
                return Err("Focus verification requires a peer instance guard".into())
            },
            Self::Prompt {
                text,
                submission_id,
            } => AgentRequest::Prompt {
                pane_id,
                expected_session_id: Some(session_id),
                submission_id: Some(submission_id),
                preserve_draft: false,
                prompt: text,
                wait: false,
                timeout_ms: 30_000,
                accept_steered: true,
            },
            Self::Read { lines } => AgentRequest::Read {
                pane_id,
                expected_session_id: Some(session_id),
                lines,
            },
            Self::SendKeys { keys } => AgentRequest::SendKeys {
                pane_id,
                expected_session_id: Some(session_id),
                keys: keys
                    .iter()
                    .map(|key| key.parse::<KeyWithModifier>())
                    .collect::<Result<_, _>>()
                    .map_err(|error| error.to_string())?,
            },
        })
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum AgentRequest {
    WebGuarded {
        pane_id: PaneId,
        expected_kind: String,
        expected_session_id: String,
        action: WebAgentAction,
    },
    WebPeerGuarded {
        expected_instance: String,
        pane_id: PaneId,
        expected_kind: String,
        expected_session_id: String,
        action: WebAgentAction,
    },
    /// Read-only feature negotiation before sending placement to an older server.
    LaunchSupport,
    LaunchStatus {
        launch_id: String,
    },
    Launch {
        launch_id: String,
        request: super::launch::LaunchRequest,
    },
    SpawnPlacementSupport,
    SpawnStackSupport,
    /// Read-only negotiation before sending a suppressed launch to an older server.
    SpawnSuppressedSupport,
    /// Read-only feature negotiation before sending a sandboxed spawn to an older server.
    SpawnBubblewrapSupport,
    List {
        project: Option<String>,
    },
    /// Account usage reported by the provider on this session's host.
    Usage {
        provider: String,
    },
    CaptureController {
        pane_ref: yinz_core::internal_ids::SupervisorId,
        pane_id: PaneId,
    },
    // Older servers ignore unknown struct fields. A distinct wire tag prevents
    // them from enqueueing a notification after its deadline.
    #[serde(rename = "NotifyIfYieldedBefore")]
    NotifyIfYielded {
        pane_ref: yinz_core::internal_ids::SupervisorId,
        target: ControllerTarget,
        expected: ControllerYield,
        expires_at_unix_ms: yinz_core::units::UnixMillis,
        message: String,
    },
    CloseoutSupport,
    CloseoutSnapshot {
        pane_id: PaneId,
    },
    CloseoutClose {
        fence: CloseoutFence,
    },
    CloseCompleted {
        submission_id: String,
        pane_id: PaneId,
        expected_session_id: Option<String>,
    },
    Status {
        pane_id: PaneId,
        expected_session_id: Option<String>,
    },
    Show {
        pane_id: PaneId,
        expected_session_id: Option<String>,
    },
    Hide {
        pane_id: PaneId,
        expected_session_id: Option<String>,
    },
    Spawn {
        #[serde(default)]
        placement: AgentPlacement,
        spec: AgentSpawnSpec,
        cwd: Option<PathBuf>,
        project: Option<String>,
        remote_host: Option<String>,
    },
    /// Create and register a Git project without launching a pane.
    CreateProject {
        name: String,
        destination: PathBuf,
        /// The destination's parent as the caller validated it. The host creates nothing when
        /// the path now names another directory.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parent: Option<DirectoryIdentity>,
    },
    /// Distinct wire variant so older servers cannot silently launch in another checkout.
    SpawnNewProject {
        name: String,
        destination: PathBuf,
        spec: AgentSpawnSpec,
        #[serde(default)]
        placement: AgentPlacement,
    },
    Restart {
        pane_id: PaneId,
        prompt: Option<String>,
        session: AgentRestartSession,
    },
    Prompt {
        pane_id: PaneId,
        expected_session_id: Option<String>,
        /// Caller-chosen retry identity, or a server-generated UUID when omitted.
        #[serde(default)]
        submission_id: Option<String>,
        /// Ignored compatibility field: explicit prompts always replace drafts.
        #[serde(default)]
        preserve_draft: bool,
        prompt: String,
        wait: bool,
        timeout_ms: u64,
        /// Answer `steered` once a working agent has the text and submit key, instead of
        /// waiting for its acknowledgement. Ignored with `wait`.
        #[serde(default)]
        accept_steered: bool,
    },
    Wait {
        pane_id: PaneId,
        expected_session_id: Option<String>,
        until: AgentState,
        timeout_ms: u64,
    },
    WaitTurn {
        pane_id: PaneId,
        expected_session_id: Option<String>,
        submission_id: String,
        timeout_ms: u64,
    },
    Read {
        pane_id: PaneId,
        expected_session_id: Option<String>,
        lines: usize,
    },
    ClearDraft {
        pane_id: PaneId,
        expected_session_id: String,
        input_revision: u64,
        confirm_discard: bool,
        #[serde(default)]
        interrupted: bool,
        timeout_ms: u64,
    },
    Recover {
        pane_id: PaneId,
        expected_session_id: String,
        confirm_empty: bool,
        /// The caller saw the agent stop a turn without reporting it (an Esc interrupt), so a
        /// busy or waiting record may be reset to idle.
        #[serde(default)]
        interrupted: bool,
    },
    SendKeys {
        pane_id: PaneId,
        expected_session_id: Option<String>,
        keys: Vec<KeyWithModifier>,
    },
}

/// Outcomes describe the observed operation, independently of the agent's current state.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentOutcome {
    #[default]
    Ok,
    Submitted,
    Completed,
    NeedsInput,
    Failed,
    Interrupted,
    TimedOut,
    TargetChanged,
    TargetClosed,
    Expired,
    InputRevisionMismatch,
    StatusUnavailable,
    Rejected,
    /// The requested pane was absent before this operation began.
    TargetNotFound,
    /// The requested pane has no agent record.
    NotAgent,
    /// The requested agent's process has already exited.
    TargetExited,
    /// Command input and submit key delivered; provider acceptance/completion is not verified.
    CommandSent,
    /// Text and submit key delivered to a working agent, which takes them up at its next
    /// opportunity. Acceptance is not acknowledged yet, and some providers never report it.
    Steered,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ProviderUsage {
    pub provider: String,
    pub status: ProviderUsageStatus,
    pub observed_at_ms: Option<u64>,
    pub plan: Option<String>,
    pub windows: Vec<ProviderUsageWindow>,
    pub message: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderUsageStatus {
    Ok,
    Unavailable,
    Unsupported,
    Expired,
    Error,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ProviderUsageWindow {
    pub label: String,
    pub used_percent: f64,
    pub resets_at_ms: Option<u64>,
}

/// A directory's device and inode, which stay the same when its path is renamed or replaced.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirectoryIdentity {
    pub device: u64,
    pub inode: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreatedProject {
    pub name: String,
    pub root: PathBuf,
}

/// Evidence about actual prompt writes, independent of preparation marker/clearing writes.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PromptDelivery {
    NotSent,
    Started,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct AgentResponse {
    pub outcome: AgentOutcome,
    pub agents: Vec<AgentStatus>,
    pub spawned: Option<SpawnedAgent>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<CreatedProject>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restarted: Option<RestartedAgent>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch_resources: Option<super::AgentLaunchResources>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch: Option<super::launch::LaunchReceipt>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_instance: Option<String>,
    /// Optional launch extensions, reported by `LaunchSupport`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub launch_features: Vec<String>,
    /// Agent kinds that accept prompts, reported by `LaunchSupport`. Absent when the server
    /// predates the report.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_kinds: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retained_submission: Option<RetainedSubmission>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closeout_target: Option<CloseoutFence>,
    /// Screen verified the requested pane ref and excluded lifecycle workers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ownership_verified: Option<bool>,
    /// Session and terminal pane ID that Screen verified during controller capture.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub controller_location: Option<(String, String)>,
    /// Replay boundary for a successful capture, filtered to the controller pane.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub watch_cursor: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<ProviderUsage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terminal: Option<TerminalFrame>,
    pub output: Option<String>,
    pub message: Option<String>,
    pub acknowledged: bool,
    pub turn_id: Option<String>,
    /// Stable Yinz submission identity, including providers without a turn ID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub submission_id: Option<String>,
    /// Missing means unknown. `NotSent` requires a finalized preparation failure;
    /// `Started` is recorded before the first prompt write and never downgraded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_delivery: Option<PromptDelivery>,
    /// An earlier submission that was never confirmed and caused this refusal. Clients may
    /// offer to discard it; no message matching is needed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unconfirmed_submission: Option<String>,
    /// Background work was still running when the completed turn ended. The agent's final
    /// answer can arrive in a later turn; `agent wait --until idle` returns it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub background: bool,
    /// Identified background task IDs still unresolved when the response was built. Set only
    /// with `background`; empty when the work has no known identity.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub background_tasks: Vec<String>,
}

/// Part or all of a pane checkpoint, or a contiguous range of subsequent PTY bytes.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TerminalFrame {
    pub cols: usize,
    pub rows: usize,
    pub cursor: String,
    pub snapshot: bool,
    /// Fetch the next snapshot part with this cursor before enabling input.
    #[serde(default)]
    pub snapshot_continues: bool,
    #[serde(default)]
    pub supports_kitty_keyboard_protocol: bool,
    /// Raw terminal bytes, which can split a UTF-8 character across reads.
    #[serde(with = "terminal_data")]
    pub data: Vec<u8>,
}

mod terminal_data {
    use base64::{display::Base64Display, engine::general_purpose::STANDARD, Engine};
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(data: &[u8], serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(&Base64Display::new(data, &STANDARD))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<u8>, D::Error> {
        STANDARD
            .decode(String::deserialize(deserializer)?)
            .map_err(serde::de::Error::custom)
    }
}

impl AgentResponse {
    pub fn new(outcome: AgentOutcome) -> Self {
        Self {
            outcome,
            ..Default::default()
        }
    }
}

/// Qualified past execution, never a claim of live agent availability.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RetainedSubmission {
    pub server_instance: String,
    pub session: String,
    #[serde(with = "pane_string")]
    pub pane_id: PaneId,
    pub kind: String,
    pub cwd: String,
    pub conversation_id: String,
    pub submission_id: String,
    pub turn_id: Option<String>,
    pub prompt_id: String,
    pub acknowledged: bool,
    pub prompt_delivery: PromptDelivery,
    pub outcome: AgentOutcome,
    pub message: Option<String>,
    pub answered: bool,
    pub quiescent: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, strum_macros::Display)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
pub enum NotReadyReason {
    ClearingDraft,
    PromptUnsupported,
    NotIdle,
    PendingSubmission,
    /// An acknowledged turn still owns the input until completion or explicit recovery.
    UnresolvedTurn,
    UnconsumedInput,
    /// An agent detected in the pane's foreground that Yinz did not launch. It cannot be
    /// prompted; relaunch it with `agent spawn`.
    Unmanaged,
}

/// The capability checks sampled together by the screen thread. These explain
/// `prompt_unsupported`; activity and input consumption are separate checks.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AgentReadiness {
    pub kind_supported: bool,
    pub reported: bool,
    pub lifecycle_kind: Option<String>,
    pub lifecycle_session_id: Option<String>,
    pub lifecycle_matches: bool,
    pub provisional_lifecycle: bool,
    /// Includes worker/stateless hooks; age alone cannot establish readiness.
    pub last_report_age_ms: Option<u64>,
    pub held: bool,
    pub exited: bool,
    pub agent_exited: bool,
    pub suspended: bool,
    pub sync_active: bool,
    pub excluded_from_sync: bool,
    pub command_present: bool,
    pub command_kind: Option<String>,
    pub process_matches: bool,
    pub bracketed_paste: bool,
}

impl AgentReadiness {
    pub fn status_available(&self) -> bool {
        self.reported && (self.lifecycle_matches || self.provisional_lifecycle)
    }

    pub fn prompt_supported(&self) -> bool {
        self.kind_supported
            && self.status_available()
            && !self.held
            && !self.exited
            && !self.agent_exited
            && !self.suspended
            && !(self.sync_active && self.excluded_from_sync)
            && self.process_matches
            && self.bracketed_paste
    }

    /// Return every failed capability check, including failures masked by another.
    pub fn failures(&self) -> Vec<&'static str> {
        [
            (!self.kind_supported, "unsupported_kind"),
            (!self.reported, "not_reported"),
            (
                !self.lifecycle_matches && !self.provisional_lifecycle,
                if self.lifecycle_kind.is_none() {
                    "lifecycle_missing"
                } else {
                    "lifecycle_mismatch"
                },
            ),
            (self.held, "held"),
            (self.exited, "pane_exited"),
            (self.agent_exited, "agent_exited"),
            (self.suspended, "suspended"),
            (self.sync_active && self.excluded_from_sync, "sync_excluded"),
            (
                !self.process_matches,
                if self.command_present {
                    "command_mismatch"
                } else {
                    "unmanaged"
                },
            ),
            (!self.bracketed_paste, "bracketed_paste_disabled"),
        ]
        .into_iter()
        .filter_map(|(failed, reason)| failed.then_some(reason))
        .collect()
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AgentStatus {
    #[serde(with = "pane_string")]
    pub pane_id: PaneId,
    pub session: String,
    pub host_id: yinz_core::internal_ids::HostId,
    pub tab_id: Option<yinz_core::internal_ids::TabId>,
    #[serde(default)]
    pub is_suppressed: bool,
    pub target: yinz_core::command::PaneTarget,
    pub agent: AgentInfo,
    /// Reported presentation only, never completion evidence.
    #[serde(
        default,
        skip_serializing_if = "crate::program_status::ProgramStatusView::is_empty"
    )]
    pub program_status: crate::program_status::ProgramStatusView,
    pub cwd: Option<String>,
    pub branch: Option<String>,
    /// Whether a text prompt can safely be submitted. Independent of activity:
    /// Claude can be busy with a turn or background workers and still accept steering.
    pub ready: bool,
    #[serde(default)]
    pub not_ready_reason: Option<NotReadyReason>,
    pub status_available: bool,
    pub prompt_supported: bool,
    /// Absent in responses from older servers.
    #[serde(default)]
    pub readiness: Option<AgentReadiness>,
    #[serde(default)]
    pub input_revision: Option<u64>,
    #[serde(default)]
    pub clear_draft_supported: bool,
    /// The agent reported work that runs in the background after its turn ended.
    #[serde(default)]
    pub background: bool,
    /// IDs of identified background tasks whose completion Yinz has not yet observed: Claude's
    /// asynchronous Bash and Agent launches, or those another provider's hook reported. Empty
    /// when none are pending, including when `background` rests only on Claude's session
    /// registry or on a report that named no tasks.
    #[serde(default)]
    pub background_tasks: Vec<String>,
}

mod pane_string {
    use super::*;

    pub fn serialize<S: serde::Serializer>(
        pane: &PaneId,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        serializer.collect_str(pane)
    }

    pub fn deserialize<'de, D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> Result<PaneId, D::Error> {
        String::deserialize(deserializer)?
            .parse()
            .map_err(serde::de::Error::custom)
    }
}

/// The caller registers this before writing and verifies pane identity and input ownership.
/// Codex and Muse require provider turn IDs; Claude requires prompt IDs and transcript
/// confirmation.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptObservation {
    kind: String,
    conversation_id: String,
    prompt_sha256: String,
    claude_prompt_sha256: Option<String>,
    provider_prompt_sha256: Option<String>,
    supported: bool,
    prompt_id: Option<String>,
    acknowledged: bool,
    waiting_before_submit: bool,
    turn_id: Option<String>,
    background: bool,
    finished: bool,
}

impl PromptObservation {
    pub fn new(kind: &str, conversation_id: &str, prompt: &str) -> Self {
        let provider = super::provider::registered_provider(kind);
        let input = provider
            .as_ref()
            .and_then(|provider| provider.input.as_ref());
        Self::with_input(kind, conversation_id, prompt, input)
    }

    /// Observe using the same provider snapshot that prepared the terminal input.
    pub fn with_input(
        kind: &str,
        conversation_id: &str,
        prompt: &str,
        input: Option<&AgentInput>,
    ) -> Self {
        Self {
            kind: kind.to_owned(),
            conversation_id: conversation_id.to_owned(),
            prompt_sha256: if kind == "pi" {
                // Pi's editor replaces each pasted tab with four spaces.
                prompt_sha256(&pi_prompt_text(prompt).replace('\t', "    "))
            } else {
                prompt_sha256(prompt)
            },
            claude_prompt_sha256: (kind == "claude")
                .then(|| prompt_sha256(&claude_prompt_text(prompt))),
            provider_prompt_sha256: input.map(|input| {
                prompt_sha256(&format!(
                    "{}{}",
                    input.paste_prefix,
                    prompt.replace('\n', &input.newline),
                ))
            }),
            supported: builtin_prompt_supported(kind) || input.is_some(),
            prompt_id: None,
            acknowledged: false,
            waiting_before_submit: false,
            turn_id: None,
            background: false,
            finished: false,
        }
    }

    /// Observe a provider-acknowledged turn, including human and background turns.
    /// No prompt text is retained by lifecycle subscribers.
    pub fn from_accepted_hook(kind: &str, hook: &AgentHook) -> Self {
        let mut observation = Self::with_input(
            kind,
            hook.session_id(),
            hook.prompt_text().unwrap_or_default(),
            None,
        );
        if let Some(fingerprint) = hook.prompt_sha256() {
            observation.prompt_sha256 = fingerprint.to_owned();
        }
        observation.supported = true;
        observation.acknowledged = true;
        observation.turn_id = hook
            .turn_id()
            .filter(|id| !id.is_empty())
            .map(str::to_owned);
        observation.prompt_id = hook
            .prompt_id()
            .filter(|id| !id.is_empty())
            .map(str::to_owned);
        observation
    }

    /// Whether this is the exact provider turn accepted by this observation.
    pub fn acknowledges(&self, hook: &AgentHook) -> bool {
        self.acknowledged
            && self.conversation_id == hook.session_id()
            && self.turn_id.as_deref() == hook.turn_id().filter(|id| !id.is_empty())
            && self.prompt_id.as_deref() == hook.prompt_id().filter(|id| !id.is_empty())
    }

    pub fn belongs_to_conversation(&self, kind: &str, conversation: &str) -> bool {
        self.kind == kind && self.conversation_id == conversation
    }

    /// Follow a declared reset into the conversation it started.
    pub fn move_to_conversation(&mut self, conversation: &str) {
        self.conversation_id = conversation.to_owned();
    }

    /// Whether a submit hook carries this text, in whatever conversation it reports.
    pub fn matches_text(&self, hook: &AgentHook) -> bool {
        hook.hook_event_name() == "UserPromptSubmit"
            && submit_matches(
                hook,
                &self.kind,
                &self.prompt_sha256,
                &self.claude_prompt_sha256,
                &self.provider_prompt_sha256,
            )
    }

    pub fn supported(&self) -> bool {
        self.supported
    }

    pub fn acknowledged(&self) -> bool {
        self.acknowledged
    }

    /// A verified Pi dialog shown before its submit handler has assigned a turn ID.
    pub fn waiting_before_submit(&self) -> bool {
        self.waiting_before_submit
    }

    pub fn prompt_id(&self) -> Option<&str> {
        self.prompt_id.as_deref()
    }

    pub fn turn_id(&self) -> Option<&str> {
        self.turn_id.as_deref()
    }

    /// Whether this turn's successful confirmation left background work running,
    /// independent of pane activity.
    pub fn background(&self) -> bool {
        self.background
    }

    /// A caller may submit literal notification XML as ordinary task text. A matching
    /// fingerprint takes precedence over recognizing a provider-generated notification.
    pub fn matches_submission(&self, hook: &AgentHook) -> bool {
        hook.hook_event_name() == "UserPromptSubmit"
            && claude_recovered_after(hook).is_none()
            && (!self.acknowledged || self.acknowledges(hook))
            && (self.conversation_id.is_empty() || hook.session_id() == self.conversation_id)
            && submit_matches(
                hook,
                &self.kind,
                &self.prompt_sha256,
                &self.claude_prompt_sha256,
                &self.provider_prompt_sha256,
            )
    }

    /// Whether one submit hook could match both observations, so a late acceptance could not
    /// be attributed to either of them alone.
    pub fn shares_fingerprint(&self, other: &Self) -> bool {
        let fingerprints = |observation: &Self| {
            let mut set = vec![observation.prompt_sha256.clone()];
            if observation.kind == "claude" {
                set.extend(observation.claude_prompt_sha256.clone());
            }
            set.extend(observation.provider_prompt_sha256.clone());
            set
        };
        let theirs = fingerprints(other);
        self.kind == other.kind
            && (self.conversation_id.is_empty()
                || other.conversation_id.is_empty()
                || self.conversation_id == other.conversation_id)
            && fingerprints(self).iter().any(|own| theirs.contains(own))
    }

    /// `Submitted` means a matching prompt hook arrived, never merely a successful PTY write.
    /// Completion is emitted at most once. Uncertainty keeps observing valid late hooks.
    /// An old completion cannot accept a prompt.
    pub fn observe(
        &mut self,
        event: &AgentEvent,
        hook: Option<&AgentHook>,
    ) -> Option<AgentOutcome> {
        if hook.is_some_and(AgentHook::archive_only) {
            return None;
        }
        self.waiting_before_submit = false;
        if self.finished {
            return None;
        }
        let outcome = self.observe_event(event, hook);
        if outcome.is_some_and(|outcome| {
            matches!(
                outcome,
                AgentOutcome::Completed | AgentOutcome::Failed | AgentOutcome::TargetChanged
            )
        }) || (outcome == Some(AgentOutcome::Interrupted)
            && self.kind == "claude"
            && hook.is_some_and(AgentHook::is_claude_interruption))
        {
            self.finished = true;
        }
        outcome
    }

    fn observe_event(
        &mut self,
        event: &AgentEvent,
        hook: Option<&AgentHook>,
    ) -> Option<AgentOutcome> {
        if !self.supported {
            return Some(AgentOutcome::StatusUnavailable);
        }
        let Some(hook) = hook else {
            return Some(AgentOutcome::StatusUnavailable);
        };
        // Transcript recovery knows a provider prompt, not which caller submitted it.
        if claude_recovered_after(hook).is_some() && !self.acknowledged {
            return None;
        }
        if hook.is_worker() {
            return (event.kind == self.kind
                && hook.session_id() == self.conversation_id
                && event.session_id.as_deref() == Some(self.conversation_id.as_str())
                && hook.state_for(&event.kind) == Some(AgentState::Waiting)
                && hook.needs_a_person())
            .then_some(AgentOutcome::NeedsInput);
        }
        if self.kind == "agy"
            && agy_turn_complete(hook).is_some()
            && (hook.session_id().is_empty()
                || hook.session_id() != self.conversation_id
                || hook.prompt_id().is_none_or(str::is_empty)
                || hook.prompt_id() != self.prompt_id.as_deref())
        {
            return None;
        }
        if hook.session_id().is_empty() || event.session_id.as_deref().is_none_or(str::is_empty) {
            return Some(AgentOutcome::StatusUnavailable);
        }
        // Fresh Muse and AGY panes bind on the first matching submit.
        if matches!(self.kind.as_str(), "muse" | "agy")
            && self.conversation_id.is_empty()
            && !self.acknowledged
            && event.kind == self.kind
            && event.session_id.as_deref() == Some(hook.session_id())
        {
            if hook.hook_event_name() == "SessionStart" && hook.source() != Some("compact") {
                return None;
            }
            if hook.hook_event_name() == "UserPromptSubmit" {
                if !submit_matches(
                    hook,
                    self.kind.as_str(),
                    &self.prompt_sha256,
                    &self.claude_prompt_sha256,
                    &self.provider_prompt_sha256,
                ) {
                    return Some(AgentOutcome::Interrupted);
                }
                if hook.turn_id().filter(|id| !id.is_empty()).is_none()
                    || (self.kind == "agy" && hook.prompt_id().is_none_or(str::is_empty))
                {
                    return Some(AgentOutcome::StatusUnavailable);
                }
                self.conversation_id = hook.session_id().to_owned();
            }
        }
        if event.kind != self.kind
            || hook.session_id() != self.conversation_id
            || event.session_id.as_deref() != Some(self.conversation_id.as_str())
            || hook.hook_event_name() == "SessionEnd"
        {
            return Some(AgentOutcome::TargetChanged);
        }
        if hook.hook_event_name() == "SessionStart" && hook.source() != Some("compact") {
            // A repeat start of this conversation is not a replacement until a turn is accepted:
            // Codex defers its own SessionStart until the first turn begins, after Yinz announced
            // the conversation, and Claude repeats hooks once per hook registration.
            return self.acknowledged.then_some(AgentOutcome::TargetChanged);
        }
        if is_claude_task_notification(&self.kind, hook) && !self.matches_submission(hook) {
            // Claude starts these turns itself when background work finishes, possibly before
            // this prompt's own submission or confirmation arrives. They carry no caller input.
            return None;
        }
        if hook.hook_event_name() == "UserPromptSubmit" {
            // A steering prompt starts another observation; it never replaces this one.
            if self.kind == "claude" && self.acknowledged {
                return None;
            }
            if !submit_matches(
                hook,
                self.kind.as_str(),
                &self.prompt_sha256,
                &self.claude_prompt_sha256,
                &self.provider_prompt_sha256,
            ) {
                return Some(AgentOutcome::Interrupted);
            }
            let turn_id = hook
                .turn_id()
                .filter(|id| !id.is_empty())
                .map(str::to_owned);
            let prompt_id = hook
                .prompt_id()
                .filter(|id| !id.is_empty())
                .map(str::to_owned);
            if (!matches!(self.kind.as_str(), "claude" | "agy") && turn_id.is_none())
                || (matches!(self.kind.as_str(), "claude" | "agy") && prompt_id.is_none())
            {
                return Some(AgentOutcome::StatusUnavailable);
            }
            if self.acknowledged {
                return (turn_id != self.turn_id || prompt_id != self.prompt_id)
                    .then_some(AgentOutcome::Interrupted);
            }
            self.acknowledged = true;
            self.turn_id = turn_id;
            self.prompt_id = prompt_id;
            return Some(AgentOutcome::Submitted);
        }
        if !self.acknowledged {
            self.waiting_before_submit = self.kind == "pi"
                && hook.hook_event_name() == "Elicitation"
                && hook.turn_id().is_none();
            return self
                .waiting_before_submit
                .then_some(AgentOutcome::NeedsInput);
        }
        if self.kind == "pi" && hook.turn_id() != self.turn_id.as_deref() {
            return None;
        }
        // A human wait in this conversation ends the wait even without turn
        // identity: Muse's approval notification is session-scoped, and a pane
        // blocked on a person is blocked whatever turn the provider names.
        // Completions below still require the acknowledged turn.
        if hook.state_for(&event.kind) == Some(AgentState::Waiting) && hook.needs_a_person() {
            return Some(AgentOutcome::NeedsInput);
        }
        if !matches!(self.kind.as_str(), "claude" | "agy")
            && self
                .turn_id
                .as_deref()
                .is_some_and(|turn| hook.turn_id() != Some(turn))
        {
            return None;
        }
        if self.kind == "claude"
            && hook.prompt_id().is_some()
            && hook.prompt_id() != self.prompt_id.as_deref()
        {
            return None;
        }
        let claude = hook.claude();
        match hook.hook_event_name() {
            "Stop" if self.kind == "claude" => {
                if hook.prompt_id() != self.prompt_id.as_deref() {
                    return None;
                }
                let interrupted = claude.and_then(|claude| claude.interrupted.value());
                let background = claude.and_then(|claude| claude.background.value());
                claude
                    .and_then(|claude| claude.turn_complete.value())
                    .map(|complete| {
                        if interrupted == Some(true) {
                            if hook.is_claude_interruption() {
                                AgentOutcome::Interrupted
                            } else {
                                AgentOutcome::StatusUnavailable
                            }
                        } else if complete {
                            self.background = background == Some(true);
                            AgentOutcome::Completed
                        } else {
                            AgentOutcome::StatusUnavailable
                        }
                    })
            },
            "Stop" if self.kind == "agy" => {
                if hook.prompt_id() != self.prompt_id.as_deref() {
                    return None;
                }
                agy_turn_complete(hook).map(|complete| {
                    if complete {
                        AgentOutcome::Completed
                    } else {
                        AgentOutcome::StatusUnavailable
                    }
                })
            },
            "Stop" => Some(AgentOutcome::Completed),
            "StopFailure" if self.kind == "claude" => (self.prompt_id.is_some()
                && hook.prompt_id() == self.prompt_id.as_deref())
            .then_some(AgentOutcome::Failed),
            "StopFailure" => Some(AgentOutcome::Failed),
            "Interrupt" => Some(AgentOutcome::Interrupted),
            _ => None,
        }
    }
}

/// Whether a submit hook carries the prompt under observation: its fingerprint, or the
/// prompt itself hashed the same way, matches what was sent. One reading for the pinned
/// acknowledgement and the first provisional submission, so the two cannot disagree.
fn submit_matches(
    hook: &AgentHook,
    kind: &str,
    expected: &str,
    claude_expected: &Option<String>,
    provider_expected: &Option<String>,
) -> bool {
    let fingerprint = hook
        .prompt_sha256()
        .map(str::to_owned)
        .or_else(|| hook.prompt_text().map(prompt_sha256));
    fingerprint.as_deref() == Some(expected)
        || (kind == "claude" && fingerprint == *claude_expected)
        || (provider_expected.is_some() && fingerprint == *provider_expected)
}

/// Fingerprint of a prompt as the agent received it: CRLF normalized, then
/// [`submitted_prompt`].
pub fn prompt_sha256(prompt: &str) -> String {
    let prompt = prompt.replace("\r\n", "\n");
    Sha256::digest(submitted_prompt(&prompt).as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Claude 2.1.285 strips these format controls; emoji joiners remain significant.
pub fn claude_prompt_text(text: &str) -> Cow<'_, str> {
    if text.contains(['\u{200b}', '\u{202e}']) {
        Cow::Owned(text.replace(['\u{200b}', '\u{202e}'], ""))
    } else {
        Cow::Borrowed(text)
    }
}

/// Pi submits JavaScript-trimmed text: unlike Rust, it trims BOM but not NEXT LINE.
pub fn pi_prompt_text(text: &str) -> &str {
    text.trim_matches(|c: char| c == '\u{feff}' || (c.is_whitespace() && c != '\u{0085}'))
}

/// Whether `prompt` is exactly the command that starts a new conversation in place: Claude's
/// `/clear`, Codex's or Pi's `/new`, or the one a plugin provider declares.
pub fn is_conversation_reset(kind: &str, input: Option<&AgentInput>, prompt: &str) -> bool {
    matches!(
        (kind, prompt),
        ("claude", "/clear") | ("codex" | "pi", "/new")
    ) || input.is_some_and(|input| input.is_reset(prompt))
}

/// Whether the provider declares the input and hook correlation needed for safe prompting.
pub fn supports_prompt(kind: &str) -> bool {
    builtin_prompt_supported(kind)
        || super::provider::registered_provider(kind)
            .is_some_and(|provider| provider.input.is_some())
}

/// Every builtin and registered kind that [`supports_prompt`] accepts, sorted.
pub fn prompt_kinds() -> Vec<String> {
    let mut kinds: Vec<String> = super::KINDS
        .iter()
        .filter(|kind| builtin_prompt_supported(kind))
        .map(|kind| (*kind).to_owned())
        .chain(
            super::provider::providers()
                .into_iter()
                .filter(|provider| provider.input.is_some())
                .map(|provider| provider.kind),
        )
        .collect();
    kinds.sort_unstable();
    kinds
}

fn builtin_prompt_supported(kind: &str) -> bool {
    matches!(kind, "claude" | "codex" | "muse" | "agy" | "pi")
}

/// Commands do not produce the lifecycle acknowledgement required by prompt submission.
pub fn is_command_prompt(kind: &str, prompt: &str) -> bool {
    let provider = super::provider::registered_provider(kind);
    is_command_with_input(
        kind,
        provider.as_ref().and_then(|p| p.input.as_ref()),
        prompt,
    )
}

pub fn is_command_with_input(kind: &str, input: Option<&AgentInput>, prompt: &str) -> bool {
    if is_conversation_reset(kind, input, prompt) {
        return false;
    }
    let text = if kind == "claude" {
        claude_prompt_text(prompt)
    } else {
        Cow::Borrowed(prompt)
    };
    let text = if kind == "pi" {
        pi_prompt_text(&text)
    } else {
        text.trim_start()
    };
    if let Some(input) = input {
        return input.is_command_prompt(text);
    }
    text.starts_with('/') || (matches!(kind, "claude" | "pi") && text.starts_with('!'))
}

/// Web commands use the interactive command parser, independently of prompt hooks.
/// Type the command token so paste placeholders cannot hide it. Paste arguments verbatim,
/// except for a plugin provider's declared newline. A declared reset is typed whole.
/// Providers without a verified or declared command input path fail closed.
pub fn web_slash_input(
    kind: &str,
    input: Option<&AgentInput>,
    text: &str,
) -> Result<(Vec<u8>, Vec<u8>), &'static str> {
    if !matches!(kind, "claude" | "codex" | "pi")
        && !input.is_some_and(|input| input.slash_commands)
    {
        return Err(
            "slash command input is unsupported for this provider; use its terminal interface",
        );
    }
    let text = if kind == "claude" {
        claude_prompt_text(text)
    } else {
        Cow::Borrowed(text)
    };
    let text = if kind == "pi" {
        pi_prompt_text(&text)
    } else {
        text.trim()
    };
    let end = text.find(char::is_whitespace).unwrap_or(text.len());
    if !text.starts_with('/') || end <= 1 {
        return Err("enter a slash command name, optionally followed by arguments");
    }
    let Some(input) = input else {
        return Ok((
            text.as_bytes()[..end].to_vec(),
            text.as_bytes()[end..].to_vec(),
        ));
    };
    if input.is_reset(text) {
        return Ok((text.as_bytes().to_vec(), Vec::new()));
    }
    Ok((
        text.as_bytes()[..end].to_vec(),
        text[end..].replace('\n', &input.newline).into_bytes(),
    ))
}

/// Whether a hook submits a turn Claude starts by itself when background work finishes. Its
/// `UserPromptSubmit.prompt` is one or more `<task-notification>` elements.
pub fn is_claude_task_notification(kind: &str, hook: &AgentHook) -> bool {
    kind == "claude"
        && hook.hook_event_name() == "UserPromptSubmit"
        && hook
            .prompt_text()
            .is_some_and(|prompt| prompt.trim_start().starts_with("<task-notification>"))
}

/// The preceding transcript prompt of a recovered Claude acceptance.
fn claude_recovered_after(hook: &AgentHook) -> Option<&str> {
    hook.claude()?.recovered_after.as_str()
}

/// Antigravity's host-side turn confirmation.
fn agy_turn_complete(hook: &AgentHook) -> Option<bool> {
    hook.agy()?.turn_complete.value()
}

/// Typed ahead of an ordinary paste Claude may collapse, to identify its body as instructions.
pub const PASTE_LEAD_IN: &str = "Follow the instructions in the pasted text:";

/// Whether a prompt is typed behind [`PASTE_LEAD_IN`]. Command prefixes must stay at the start
/// of the input. The cutoff is loose on purpose: an inline paste still reads correctly.
pub fn needs_paste_lead_in(kind: &str, prompt: &str) -> bool {
    kind == "claude"
        && !prompt.starts_with(['/', '!', '#'])
        && (prompt.trim().contains('\n') || prompt.len() >= 500)
}

/// The prompt a submission carried, without pasted-content wrappers, the lead-in typed ahead of
/// them, or outer whitespace.
pub fn submitted_prompt(text: &str) -> Cow<'_, str> {
    fn strip(text: &str) -> &str {
        let text = text.trim();
        text.strip_prefix(PASTE_LEAD_IN).map_or(text, str::trim)
    }
    match unwrap_pasted_content(text) {
        Cow::Borrowed(text) => Cow::Borrowed(strip(text)),
        Cow::Owned(text) => Cow::Owned(strip(&text).to_owned()),
    }
}

/// The part of a pasted-content tag both the opener and the closer spell.
const PASTED_CONTENT_NAME: &str = "pasted_content id=\"";

/// One `<pasted_content id="X">` or `</pasted_content id="X">` in a prompt.
struct PastedContentTag<'a> {
    start: usize,
    end: usize,
    id: &'a str,
    close: bool,
}

/// Every well-formed pasted-content tag in `text`, in order. One pass: an id ends at the first
/// quote, angle bracket or newline, so no two tags' scans overlap.
fn pasted_content_tags(text: &str) -> Vec<PastedContentTag<'_>> {
    let mut tags = Vec::new();
    let mut from = 0;
    while let Some(found) = text[from..].find(PASTED_CONTENT_NAME) {
        let name = from + found;
        from = name + PASTED_CONTENT_NAME.len();
        let (start, close) = if text[..name].ends_with("</") {
            (name - 2, true)
        } else if text[..name].ends_with('<') {
            (name - 1, false)
        } else {
            continue;
        };
        let rest = &text[from..];
        let Some(id_len) = rest.find(['"', '<', '>', '\n']) else {
            continue;
        };
        if id_len == 0 || !rest[id_len..].starts_with("\">") {
            continue;
        }
        tags.push(PastedContentTag {
            start,
            end: from + id_len + 2,
            id: &rest[..id_len],
            close,
        });
    }
    tags
}

/// Claude collapses a long paste into a chip and reports it in `UserPromptSubmit.prompt` as
/// `<pasted_content id="X">\nBODY\n</pasted_content id="X">`. This replaces each such element
/// with its body so the prompt reads as what was pasted. An opener pairs with the first closer
/// with the same id; one without a closer, or whose element would cross its enclosing one, is
/// left as written.
///
/// Elements inside a body are unwrapped too. Claude's wrapper and one the user typed look the
/// same, so only a canonical form — every element unwrapped — fingerprints a typed prompt and
/// the hooked copy Claude wrapped around it alike. Linear in the text: it runs on the screen
/// thread for every prompt hook.
pub fn unwrap_pasted_content(text: &str) -> Cow<'_, str> {
    if !text.contains(PASTED_CONTENT_NAME) {
        return Cow::Borrowed(text);
    }
    let tags = pasted_content_tags(text);
    let mut closers: HashMap<&str, VecDeque<usize>> = HashMap::new();
    for (index, tag) in tags.iter().enumerate().filter(|(_, tag)| tag.close) {
        closers.entry(tag.id).or_default().push_back(index);
    }
    // (closer index, output length where the body starts) per open element.
    let mut open: Vec<(usize, usize)> = Vec::new();
    let mut unwrapped = String::new();
    let mut cursor = 0;
    for (index, tag) in tags.iter().enumerate() {
        if tag.close {
            let Some((_, body_start)) = open.pop_if(|&mut (closer, _)| closer == index) else {
                continue;
            };
            unwrapped.push_str(&text[cursor..tag.start]);
            if unwrapped.len() > body_start && unwrapped.ends_with('\n') {
                unwrapped.pop();
            }
            cursor = tag.end;
            continue;
        }
        let Some(queue) = closers.get_mut(tag.id) else {
            continue;
        };
        while queue.front().is_some_and(|closer| *closer < index) {
            queue.pop_front();
        }
        let Some(&closer) = queue.front() else {
            continue;
        };
        if open.last().is_some_and(|(outer, _)| closer >= *outer) {
            continue;
        }
        unwrapped.push_str(&text[cursor..tag.start]);
        cursor = tag.end;
        if text[cursor..].starts_with('\n') {
            cursor += 1;
        }
        open.push((closer, unwrapped.len()));
    }
    if cursor == 0 {
        return Cow::Borrowed(text);
    }
    unwrapped.push_str(&text[cursor..]);
    Cow::Owned(unwrapped)
}

#[cfg(test)]
#[path = "unit/control_tests.rs"]
mod tests;
