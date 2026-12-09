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
/// `--native-entry <revision>`: the leased native resume-input entry revision that follows the
/// `--resume-client <path>` pair.
pub const NATIVE_ENTRY_ARG: &str = "--native-entry";
/// `--native-expect <forward|rollback> <attempt-sequence> <grant-fingerprint>`: the attempt the
/// launcher authorized for this exec. It carries no bearer value, because argv is world-readable.
pub const NATIVE_EXPECT_ARG: &str = "--native-expect";
/// Print the exact native resume-input support of this executable as JSON, then exit.
pub const NATIVE_INPUT_SUPPORT_ARG: &str = "--native-resume-support";
/// Print the exact Linux clipboard publisher lease support of this executable as JSON, then
/// exit. Launchers that carry a publisher lease probe both images with it (#333). It is
/// separate from [`NATIVE_INPUT_SUPPORT_ARG`], so lease-free launches of images without the
/// publisher lease keep working.
pub const NATIVE_CLIPBOARD_PUBLISHER_SUPPORT_ARG: &str = "--native-clipboard-publisher-support";
/// The only publisher lease revision this build serves and claims.
pub const NATIVE_CLIPBOARD_PUBLISHER_LEASE_REVISION: u32 = 1;
/// The only `--native-entry` revision this build accepts.
pub const NATIVE_INPUT_ENTRY_REVISION: u32 = 1;

/// Native replacement protocol and versioned record support. Kept separate from ANSI restart.
pub const NATIVE_RESUME_REVISION: u32 = 1;

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NativeClaim {
    pub attempt: uuid::Uuid,
    pub generation: u32,
    pub destination: crate::session_update::ServerIdentity,
}

impl NativeClaim {
    /// A stable, non-secret identifier for this exact claim: lowercase hex SHA-256 over a
    /// fixed-order encoding of the attempt, generation and destination. Logs, argv and on-disk
    /// consumption markers carry this instead of the bearer-like attempt.
    pub fn fingerprint(&self) -> String {
        use sha2::{Digest, Sha256};
        let instance = self.destination.server_instance.as_bytes();
        let mut hash = Sha256::new();
        hash.update(b"yinz-native-claim-v1\0");
        hash.update(self.attempt.as_bytes());
        hash.update(self.generation.to_be_bytes());
        hash.update(self.destination.server_pid.to_be_bytes());
        hash.update((instance.len() as u64).to_be_bytes());
        hash.update(instance);
        hash.finalize()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }
}

impl std::fmt::Debug for NativeClaim {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NativeClaim")
            .field("generation", &self.generation)
            .field("destination", &self.destination)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NativeGrant {
    pub revision: u32,
    pub operation: String,
    pub source_client: crate::data::ClientId,
    pub claim: NativeClaim,
}

/// Proof that a provisional attachment applied this exact baseline, presented on a
/// second, ordinary attachment that asks the destination to promote it. The ticket
/// repeats the baseline acknowledgement, so the destination can verify it without
/// depending on the order in which the two sockets reach its server loop.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NativePromotion {
    pub grant: NativeGrant,
    pub measurement: u64,
    pub sequence: u64,
    pub receipt: uuid::Uuid,
}

impl NativePromotion {
    pub fn acknowledging(header: &NativeBaselineHeader) -> Self {
        Self {
            grant: header.grant.clone(),
            measurement: header.measurement.revision,
            sequence: header.sequence,
            receipt: header.receipt,
        }
    }
}

impl std::fmt::Debug for NativePromotion {
    // The grant's claim is a bearer credential; NativeClaim's Debug omits its attempt.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NativePromotion")
            .field("operation", &self.grant.operation)
            .field("source_client", &self.grant.source_client)
            .field("claim", &self.grant.claim)
            .field("measurement", &self.measurement)
            .field("sequence", &self.sequence)
            .finish_non_exhaustive()
    }
}

pub const NATIVE_BASELINE_CELL_LIMIT: usize = 262_144;
pub const NATIVE_BASELINE_BYTE_LIMIT: usize = 16 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NativeMeasurement {
    pub revision: u64,
    pub cols: u32,
    pub rows: u32,
    pub window_pixels: Option<[u32; 2]>,
    pub cell_pixels: Option<[u32; 2]>,
}

impl NativeMeasurement {
    pub fn is_valid(self) -> bool {
        let axis = |n| (1..=u32::from(u16::MAX)).contains(&n);
        self.revision != 0
            && axis(self.cols)
            && axis(self.rows)
            && self.cols as usize * self.rows as usize <= NATIVE_BASELINE_CELL_LIMIT
            && [self.window_pixels, self.cell_pixels]
                .into_iter()
                .flatten()
                .flatten()
                .all(|component| component != 0)
            && self
                .window_pixels
                .zip(self.cell_pixels)
                .is_none_or(|([width, height], [w, h])| {
                    width / self.cols == w && height / self.rows == h
                })
    }

    pub fn size(self) -> crate::pane_size::Size {
        crate::pane_size::Size {
            cols: self.cols as usize,
            rows: self.rows as usize,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NativeControl {
    pub grant: NativeGrant,
    pub control: NativeControlKind,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum NativeControlKind {
    Measure(NativeMeasurement),
    Ack {
        measurement: u64,
        sequence: u64,
        receipt: uuid::Uuid,
    },
    Cancel,
}

/// Each baseline is a complete standalone native snapshot. Reset the decoder
/// before applying it. The outer sequence and receipt identify the ACK.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NativeBaselineHeader {
    pub grant: NativeGrant,
    pub measurement: NativeMeasurement,
    pub sequence: u64,
    pub receipt: uuid::Uuid,
    pub tab: crate::internal_ids::TabId,
    pub pane: crate::pane_id::PaneId,
}

/// A terminal response to a measurement on an admitted provisional socket.
/// Act only on a complete reply for the exact grant and a measurement sent on
/// that socket. A newer measurement sent after enqueue cannot replace it.
/// Wait for synchronized output to finish or try a smaller eligible viewport,
/// then obtain a fresh claim. EOF or a partial reply conveys no refusal reason.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NativeProjectionRefusal {
    pub grant: NativeGrant,
    pub measurement: u64,
    pub reason: NativeProjectionRefusalReason,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum NativeProjectionRefusalReason {
    PaneTextUnavailable,
}

impl std::fmt::Display for NativeProjectionRefusalReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::PaneTextUnavailable => f.write_str("migrated pane completed text is unavailable"),
        }
    }
}

impl std::error::Error for NativeProjectionRefusalReason {}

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
