//! Version two managed launches. Prompt acknowledgement is deliberately independent.
pub mod options;

use super::{control::AgentPlacement, AgentLaunchResources, AgentSpawnSpec, SpawnedAgent};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use yinz_core::{internal_ids::TabId, pane_id::PaneId};

pub const CAPABILITY: &str = "agent-launch-transaction-v2";
/// Advertised in `AgentResponse::launch_features` when launches accept `LaunchRequest::metadata`.
/// Older servers ignore the field, so callers must not send metadata without this feature.
pub const PANE_METADATA_FEATURE: &str = "pane-metadata";
pub const CONTROLLER_REF_FEATURE: &str = "controller-ref";
pub const LAUNCH_FEATURES: &[&str] = &[PANE_METADATA_FEATURE, CONTROLLER_REF_FEATURE];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LaunchRequest {
    pub placement: AgentPlacement,
    pub spec: AgentSpawnSpec,
    pub cwd: Option<PathBuf>,
    pub project: Option<String>,
    pub remote_host: Option<String>,
    #[serde(default)]
    pub new_project: Option<(String, PathBuf)>,
    /// Entries written to the new pane when it is placed. An empty map is not serialized, so
    /// the digests of requests without metadata are unchanged.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub metadata: yinz_core::pane_metadata::PaneMetadataMap,
}

impl LaunchRequest {
    /// Struct fields and environment maps have deterministic serialization order. Never store
    /// the serialized request: environment values can contain credentials.
    pub fn digest(&self) -> Result<String, serde_json::Error> {
        serde_json::to_vec(&*self.digest_form()).map(hash_request)
    }

    /// Web checkout preparation differs from the CLI even for the same effective placement.
    pub fn web_digest(&self) -> Result<String, serde_json::Error> {
        serde_json::to_vec(&("web-launch-v1", &*self.digest_form())).map(hash_request)
    }

    /// Metadata objects keep the caller's key order (serde_json `preserve_order`), which is not
    /// part of their meaning, so equal entries bind one digest whatever order they arrived in.
    fn digest_form(&self) -> std::borrow::Cow<'_, Self> {
        fn canonical(value: &serde_json::Value) -> serde_json::Value {
            match value {
                serde_json::Value::Array(items) => {
                    serde_json::Value::Array(items.iter().map(canonical).collect())
                },
                serde_json::Value::Object(entries) => {
                    let mut sorted: Vec<_> = entries.iter().collect();
                    sorted.sort_unstable_by_key(|(key, _)| *key);
                    serde_json::Value::Object(
                        sorted
                            .into_iter()
                            .map(|(key, value)| (key.clone(), canonical(value)))
                            .collect(),
                    )
                },
                other => other.clone(),
            }
        }
        if self.metadata.is_empty() {
            return std::borrow::Cow::Borrowed(self);
        }
        let mut request = self.clone();
        for value in request.metadata.values_mut() {
            *value = canonical(value);
        }
        std::borrow::Cow::Owned(request)
    }

    /// Reject metadata a pane could never retain, before anything is allocated.
    pub fn validate_metadata(&self) -> Result<(), String> {
        if self.metadata.keys().any(String::is_empty) {
            return Err("pane metadata keys must not be empty".into());
        }
        yinz_core::pane_metadata::pane_metadata_bytes(&self.metadata)
            .map(drop)
            .map_err(str::to_owned)
    }
}

pub fn web_source_digest(
    id: &str,
    kind: &str,
    session_id: &str,
    fork_provider: Option<&str>,
) -> Result<String, serde_json::Error> {
    let operation = if fork_provider.is_some() {
        "web-fork-v1"
    } else {
        "web-dupe-v1"
    };
    serde_json::to_vec(&(operation, id, kind, session_id, fork_provider)).map(hash_request)
}

fn hash_request(bytes: Vec<u8>) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LaunchOutcome {
    Pending,
    Rejected,
    Started,
    Failed,
    Cancelled,
    Unknown,
    Conflict,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LaunchPhase {
    Admits,
    Prepares,
    Starts,
    Registers,
    Aborts,
    Finished,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProcessState {
    NotStarted,
    Starting,
    Running,
    Exited,
    Unknown,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LaunchReason {
    InsufficientRoom,
    PaneLimit,
    ControllerMoved,
    ControllerClosed,
    DestinationClosed,
    RequestedGroupClosed,
    PlacementRevoked,
    PrepareFailed,
    ExecFailed,
    RegistrationFailed,
    HistoryUnavailable,
    RequestConflict,
    InvalidRequest,
    SourceChanged,
    SourceLookupFailed,
    TransportUnavailable,
    ProcessExited,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkerDisposition {
    Reserved,
    Available,
    Closed,
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaunchSlot {
    pub pane_id: PaneId,
    /// Terminal allocations are never reused within a server incarnation.
    pub process_generation: u64,
    pub tab_id: TabId,
    pub tab_incarnation: String,
    pub controller: Option<PaneId>,
    pub worker_region: Option<String>,
    pub placement_generation: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResourceOwnership {
    Borrowed,
    Created,
    RetainedAttempt,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GitResourceKind {
    Branch,
    Worktree,
    ProjectDirectory,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitResource {
    pub kind: GitResourceKind,
    pub ownership: ResourceOwnership,
    pub path: PathBuf,
    pub branch: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct LaunchManifest {
    pub slot: Option<LaunchSlot>,
    pub terminal_allocated: bool,
    pub placeholder_owned: bool,
    pub process_owned: bool,
    pub created_tab: bool,
    pub checkout: Option<AgentLaunchResources>,
    #[serde(default)]
    pub git: Vec<GitResource>,
    pub cleanup_pending: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LaunchReceipt {
    pub version: u8,
    pub launch_id: String,
    pub request_digest: String,
    pub server_instance: String,
    pub outcome: LaunchOutcome,
    pub phase: LaunchPhase,
    pub reason: Option<LaunchReason>,
    pub process: ProcessState,
    pub resources: LaunchManifest,
    pub spawned: Option<SpawnedAgent>,
    pub disposition: WorkerDisposition,
}
