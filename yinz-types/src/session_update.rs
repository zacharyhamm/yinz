//! Correlated, capability-gated commands used by the out-of-process update coordinator.
use crate::{data::ClientId, input::cli_assets::CliAssets, update_client};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

pub const PROTOCOL_VERSION: u32 = 1;
pub const COORDINATOR_ARG: &str = "--session-update";
/// The last argument of a coordinator that only ends an update whose session died before
/// anything was staged. One that does not know it refuses the invocation.
pub const SETTLE_ARG: &str = "--settle";
pub const CAPABILITIES_ARG: &str = "--update-capabilities";

/// The private name of the server that replaces a session's own during `operation`. It takes the
/// session's name only once it has adopted the terminals.
pub fn replacement_name(operation: &str) -> String {
    format!(".update-{operation}")
}

/// Applies to one update operation, including its recovery attempts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ReleaseChannel {
    #[default]
    Stable,
    Prerelease,
}

impl ReleaseChannel {
    pub fn label(self) -> &'static str {
        match self {
            Self::Stable => "stable",
            Self::Prerelease => "including prereleases",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Request {
    pub token: String,
    pub operation: String,
    pub command: Command,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Command {
    Identity,
    Inventory,
    Start,
    StartPrerelease,
    StartSource,
    Status,
    PrepareMigration,
    PrepareUpdate,
    DisconnectUpdateClient {
        client: ClientId,
    },
    ReleaseMigration {
        snapshot: PathBuf,
        /// The coordinator hands the source's unapplied agent reports to the replacement
        /// ([`Command::TakeAgentReports`]). Only then may the snapshot carry lifecycle
        /// tracking; an older coordinator leaves this unset.
        #[serde(default)]
        forward_agent_reports: bool,
        #[serde(default)]
        destination_pane_metadata: bool,
        /// The replacement can take the placeholder panes of apps that run on a client.
        #[serde(default)]
        destination_app_panes: bool,
    },
    AdoptMigration {
        snapshot: PathBuf,
    },
    AbortMigration,
    FinishMigration,
    /// Seal a released source against further agent reports and return the ones it
    /// acknowledged but never applied, oldest first. The source keeps them for a rollback.
    TakeAgentReports,
    /// Queue reports taken from the source ahead of the replacement's own, to apply
    /// after Finish.
    ReplayAgentReports {
        reports: Vec<crate::agent::report::AgentReport>,
    },
    RenameSession {
        name: String,
    },
    Notify {
        text: String,
    },
    LegacyReconnect {
        client: ClientId,
        target: crate::data::SessionConnection,
    },
    RestoreClients {
        clients: Vec<Client>,
    },
    Client {
        client: ClientId,
        request: update_client::Request,
    },
    /// Issue a native destination grant for the original `client` on a replacement whose
    /// handoff committed. Returns the [`update_client::NativeGrant`]. A newer grant
    /// supersedes any earlier attempt for the same original.
    NativeGrant {
        client: ClientId,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerIdentity {
    pub server_pid: u32,
    pub server_instance: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Reply {
    pub token: String,
    pub operation: String,
    pub result: Result<serde_json::Value, String>,
    /// Names the plugins that [`Command::PrepareUpdate`] waits for, when it waits for any. Not
    /// part of `result`, whose format older coordinators read; older servers leave it out.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub loading_plugins: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Client {
    pub id: ClientId,
    pub supports_update: bool,
    #[serde(default)]
    pub supports_source_update: bool,
    /// A native graphical participant: restart it with the native two-phase restart.
    #[serde(default)]
    pub native_update: bool,
    /// The native participant is attached through its own SSH forward (#260): its successor
    /// runs the image its own installation staged, which must admit remote-target records.
    #[serde(default)]
    pub native_remote: bool,
    pub resumed: Option<(String, ClientId)>,
    pub configuration: String,
    /// File-sourced themes for `configuration`, which omits them. Older sources leave this absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub themes: Option<String>,
    pub mode: crate::data::InputMode,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Inventory {
    pub session: String,
    pub server_pid: u32,
    /// Process incarnation, independent of the logical name and reused OS PIDs.
    pub server_instance: String,
    pub executable: PathBuf,
    pub running_version: String,
    #[serde(default)]
    pub running_binary_sha256: Option<String>,
    pub assets: CliAssets,
    pub configuration: serde_json::Value,
    /// File-sourced themes for `configuration`, which omits them. Older sources leave this absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub themes: Option<String>,
    pub clients: Vec<Client>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Capabilities {
    #[serde(default)]
    pub prerelease_update: bool,
    #[serde(default)]
    pub source_binary_sha256: Option<String>,
    #[serde(default)]
    pub source_update: bool,
    /// The image's native windows advertise source updates and its promoted successors attest
    /// their source identity (#259). Older images omit it: a source update pinning one must not
    /// replace a native window, whose successor would fail readiness after publication.
    #[serde(default)]
    pub native_source_update: bool,
    /// The image's native windows restart remote (SSH-forwarded) participants in place: its
    /// successors admit a record naming an SSH host and reattach through a fresh forward
    /// (#260). Older images omit it: an update staging one must not restart a remote window.
    #[serde(default)]
    pub native_remote_resume: bool,
    /// The image's servers grant a native restart in a session that was renamed while its update
    /// was staged. Older images accept only the name that the update started under, so an update
    /// staging one must not hand them a renamed session with a native window.
    #[serde(default)]
    pub renamed_native_restart: bool,
    pub build_version: String,
    pub client_server: usize,
    pub ssh_bootstrap: usize,
    pub update: u32,
    pub migration: u32,
    #[serde(default)]
    pub pane_metadata: bool,
    /// The image's servers can take the placeholder panes of apps that run on a client.
    #[serde(default)]
    pub app_panes: bool,
}

/// All generations on the same host and canonical installation share this identity.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Installation {
    pub host: String,
    pub executable: PathBuf,
    pub data_dir: PathBuf,
    pub running_version: String,
    pub installed_version: String,
    pub target: String,
    pub capabilities: Capabilities,
}
