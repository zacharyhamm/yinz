//! Pane-owned agent tracking transferred between sessions. Live requests never travel.
use super::control::{AgentOutcome, PromptDelivery, PromptObservation};
use super::{AgentInfo, AgentSettings, AgentState, AgentWaitReason, SpawnedAgent};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

/// A snapshot taken on the screen thread immediately before removing a pane.
/// Revisions are relative to `input_revision`; monotonic clocks restart on receipt.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentTrackingHandoff {
    pub agent: AgentInfo,
    /// The folder that the agent's conversation started in, if it is known. `agent` names the
    /// folder that it works in now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_start_cwd: Option<String>,
    #[serde(default, skip_serializing_if = "AgentSettings::is_empty")]
    pub launch_settings: AgentSettings,
    #[serde(default, skip_serializing_if = "AgentSettings::is_empty")]
    pub agent_settings: AgentSettings,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_usage: Option<super::SessionUsage>,
    pub input_revision: u64,
    /// Consumption can be unknown even when the source composer revision is zero.
    pub input_consumed: Option<bool>,
    pub lifecycle: Option<LifecycleState>,
    pub dialog_input: Option<DialogInput>,
    pub worker_waits: Option<WorkerWaits>,
    pub permission_wait: Option<PermissionWait>,
    pub launch: Option<SpawnedAgent>,
    pub submissions: VecDeque<Submission>,
    pub events: EventTrackingHandoff,
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkerWaits {
    pub parent: AgentInfo,
    pub waits: BTreeMap<String, Option<String>>,
    /// Older handoffs carry only the display text for each worker.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    #[cfg_attr(feature = "schema", schemars(extend("minProperties" = 1)))]
    pub wait_reasons: BTreeMap<String, AgentWaitReason>,
}

impl WorkerWaits {
    pub fn apply_to(&self, agent: &mut AgentInfo) {
        if let Some((worker, detail)) = self.waits.first_key_value() {
            agent.state = AgentState::Waiting;
            agent.wait_needs_a_person = true;
            agent.waiting_on = detail.clone();
            agent.wait_reason = self.wait_reasons.get(worker).copied();
            agent.detail = None;
        }
    }
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermissionWait {
    pub conversation: String,
    pub input_revision: u64,
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LifecycleState {
    pub kind: String,
    pub conversation: String,
    pub claude: ClaudeActivity,
    pub input_revision: Option<u64>,
    /// The provider turn last reported as interrupted or failed, until the next prompt. Codex
    /// finishes a cancelled turn's tool call after its `Interrupt`, and that hook must not make
    /// the idle agent busy again. `Stop` is not an end here: a blocking Stop hook continues
    /// the same turn.
    pub ended_turn: Option<String>,
    #[serde(default)]
    pub closeout_turn: Option<String>,
    pub claude_prompt_id: Option<String>,
    pub claude_confirmation: Option<bool>,
    pub claude_previous_prompt_id: Option<String>,
    pub agy_confirmation: Option<bool>,
    /// The prompt whose confirmed Claude turn left background work running, until Claude's
    /// session registry reports idle or a later turn's confirmation replaces it.
    #[serde(default)]
    pub claude_background: Option<String>,
    /// Work that a provider other than Claude reported running and has not reported ended.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub background_work: Option<super::background::BackgroundWork>,
    /// The last composer report of a plugin's provider in this conversation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub composer: Option<super::composer::ComposerReport>,
    /// Claude `<task-notification>` turns in flight, by prompt ID. They run beside the
    /// caller's prompt tracking, which they never replace.
    pub claude_notifications: BTreeMap<String, ClaudeNotification>,
    /// The final assistant text of the last completed turn, until the next caller prompt.
    pub last_message: Option<String>,
}

/// Parent presentation, worker waits, and retained turn confirmations have separate lifetimes.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct ClaudeActivity {
    #[serde(default)]
    pub obligations: super::claude_notifications::Pending,
    pub parent: Option<AgentInfo>,
    #[serde(default)]
    pub permission: Option<super::claude_permissions::Overlay>,
    /// Tool identity of each worker's visible input wait. Missing identity never permits
    /// an unrelated tool event to release the wait, including after execution completion.
    #[serde(default)]
    pub worker_wait_tools: BTreeMap<String, BTreeSet<String>>,
    #[serde(default)]
    pub uncorrelated_worker_waits: BTreeSet<String>,
    /// Released tool calls suppress reordered waiting hooks across prompts and transfers.
    #[serde(default)]
    pub released_worker_tools: BTreeMap<String, BTreeSet<String>>,
    pub turns: BTreeMap<String, ClaudeTurn>,
    pub sequence: u64,
    pub message_sequence: u64,
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaudeTurn {
    /// Transcript acceptance has not yet received its native submission evidence.
    #[serde(default)]
    pub awaiting_native_submit: bool,
    pub confirmation: Option<bool>,
    pub sequence: u64,
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaudeNotification {
    /// Processing observation can fail independently of a native input wait. Keep
    /// that wait and its permission ownership until normal input release.
    #[serde(default)]
    pub observation_unavailable: bool,
    pub waiting: Option<AgentInfo>,
    pub permission_revision: Option<u64>,
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DialogInput {
    pub kind: String,
    pub conversation: Option<String>,
    pub input_revision: u64,
    pub startup: bool,
    pub fresh_waiting: bool,
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Submission {
    #[serde(default)]
    pub prompt_delivery: Option<PromptDelivery>,
    pub id: String,
    pub kind: String,
    pub conversation: Option<String>,
    pub acknowledged: bool,
    pub turn_id: Option<String>,
    pub result: Option<SubmissionResult>,
    /// The text and submit key reached a working agent; its acknowledgement may never come.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub steered: bool,
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubmissionResult {
    pub outcome: AgentOutcome,
    pub message: Option<String>,
    #[serde(default)]
    pub background: bool,
}

/// Correlation for the destination's lifecycle feed. Subscribers, cursors, and the
/// source session's event journal remain local to the source.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventTrackingHandoff {
    pub turns: VecDeque<ObservedAgentTurn>,
    pub uncertain: Vec<(Option<String>, AgentOutcome)>,
    pub submission_id: Option<String>,
    pub turn_id: Option<String>,
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObservedAgentTurn {
    pub identity: (Option<String>, Option<String>),
    pub observation: PromptObservation,
    pub submission: Option<String>,
    pub last: Option<AgentOutcome>,
    /// The observing server’s payload-loss watermark. Imported outcomes carry no local yield evidence.
    #[serde(skip)]
    pub payload_loss_sequence: Option<u64>,
    pub ended: bool,
}
