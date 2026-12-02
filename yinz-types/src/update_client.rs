//! Capability-gated client participation in a session update.
use crate::data::SessionConnection;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

pub const PROTOCOL_VERSION: u32 = 1;
pub const DISCONNECTED_CLIENT: &str = "Update client disconnected";
pub const UNSUPPORTED_CLIENT: &str =
    "This legacy client requires a manual update/restart on its host after the session update";
pub const PARTICIPANT_ARG: &str = "--update-participant";
pub const RESUME_ARG: &str = "--resume-client";

/// Native replacement protocol and versioned record support. Kept separate from ANSI restart.
pub const NATIVE_RESUME_REVISION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NativeClaim {
    pub attempt: uuid::Uuid,
    pub generation: u32,
    pub destination: crate::session_update::ServerIdentity,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NativeGrant {
    pub operation: String,
    pub source_client: crate::data::ClientId,
    pub claim: NativeClaim,
    pub frame: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NativeRestart {
    pub operation: uuid::Uuid,
    pub source_client: crate::data::ClientId,
    pub source: crate::session_update::ServerIdentity,
    pub source_name: crate::internal_ids::SessionName,
    pub destination: crate::session_update::ServerIdentity,
    pub attempt: uuid::Uuid,
    pub installation: crate::session_update::Installation,
    pub target: SessionConnection,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pane_map: Vec<NativePaneMigration>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NativePaneMigration {
    pub source: crate::internal_ids::TerminalId,
    pub destination: crate::internal_ids::TerminalId,
    pub supervisor: [u8; 12],
}

/// Immutable identity of one server-built archive.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceArtifact {
    pub target: String,
    pub sha256: String,
    pub size: u64,
    pub binary_sha256: String,
}

/// Each helper invocation acts on one durable, operation-scoped installation journal.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ParticipantRequest {
    Inventory,
    SourceChunk {
        operation: String,
        artifact: SourceArtifact,
        offset: u64,
        bytes: Vec<u8>,
    },
    Prepare {
        operation: String,
        release: serde_json::Value,
    },
    Status {
        operation: String,
    },
    Publish {
        operation: String,
    },
    Rollback {
        operation: String,
        /// The coordinator sent `Prepare` but never recorded its success. Preparation cannot
        /// stage over another operation's active journal, so such a journal proves this
        /// operation left nothing to roll back. Omitted on the wire when false, so peers
        /// without this field exchange the same request.
        #[serde(default, skip_serializing_if = "is_false")]
        prepare_unconfirmed: bool,
    },
    Commit {
        operation: String,
    },
}

impl ParticipantRequest {
    pub fn operation(&self) -> Option<&str> {
        match self {
            Self::Inventory => None,
            Self::SourceChunk { operation, .. }
            | Self::Prepare { operation, .. }
            | Self::Status { operation }
            | Self::Publish { operation }
            | Self::Rollback { operation, .. }
            | Self::Commit { operation } => Some(operation),
        }
    }
}

fn is_false(value: &bool) -> bool {
    !*value
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ParticipantInvocation {
    pub data_dir: Option<PathBuf>,
    /// Captured before publication, so replacing the executable cannot change its identity.
    pub executable: PathBuf,
    pub request: ParticipantRequest,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ClientRequest {
    Participant(ParticipantRequest),
    /// Poll the work started by the request with this token, without starting it again.
    Poll {
        token: String,
    },
    /// Sent after the replacement has restored this client's server-side state.
    Ready {
        operation: String,
        source_client: crate::data::ClientId,
    },
    NativeRestart(Box<NativeRestart>),
    NativeReady(NativeGrant),
    NativeActivated(NativeGrant),
    Restart {
        operation: String,
        source_client: crate::data::ClientId,
        executable: PathBuf,
        target: SessionConnection,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ClientReply {
    Pending,
    Participant(serde_json::Value),
    /// The old client has accepted restart; this is not an acknowledgement of the new client.
    Restarting,
    NativeResumed(NativeGrant),
    /// A replacement client has successfully written its first session render.
    Resumed {
        operation: String,
        source_client: crate::data::ClientId,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Request {
    pub token: String,
    pub request: ClientRequest,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Reply {
    pub token: String,
    pub result: Result<ClientReply, String>,
}

#[cfg(test)]
#[path = "unit/update_client.rs"]
mod tests;
