//! Typed, single-request administration through the selected session.
use crate::internal_ids::{ClientId, PluginId};
use crate::plugin_data::{FetchRequest, Mutation};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum DataRequest {
    Catalog {
        namespace: Option<String>,
    },
    Fetch(FetchRequest),
    Count(FetchRequest),
    Apply {
        namespace: String,
        mutations: Vec<Mutation>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginOperation {
    Start,
    Reload,
    Stop,
    Inspect,
    List,
}

/// The CLI supplies its freshly read declarations as identity-selection candidates.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PluginRequest {
    pub operation: PluginOperation,
    pub target: Option<String>,
    pub configuration: Option<std::collections::BTreeMap<String, String>>,
    pub fallback: Option<crate::input::layout::RunPlugin>,
    pub candidates: Vec<crate::input::layout::RunPlugin>,
    pub caller: Option<crate::internal_ids::TerminalId>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginState {
    Loading,
    AwaitingPermission,
    Running,
    Failed,
    Stopped,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PluginStatus {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runner_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runner_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol_version: Option<u32>,

    pub id: crate::internal_ids::PluginId,
    pub location: String,
    pub configuration: std::collections::BTreeMap<String, String>,
    pub background: bool,
    pub shared: bool,
    pub clients: Vec<crate::internal_ids::ClientId>,
    pub state: PluginState,
    pub pending_permissions: Vec<crate::data::PermissionType>,
    pub latest_error: Option<String>,
    /// Whether the instance has a pane; `None` while its declaration is not yet known.
    #[serde(default)]
    pub pane: Option<bool>,
    /// The named commands the plugin has registered.
    #[serde(default)]
    pub commands: Vec<crate::plugin_commands::CommandInfo>,
    /// Sorted names of the events that any live client copy subscribes to. These are strings so
    /// a CLI can decode names added by a newer server.
    #[serde(default)]
    pub subscriptions: Vec<String>,
    /// Sorted names of the granted permissions; `None` for a builtin, which holds all of them.
    #[serde(default)]
    pub permissions: Option<Vec<String>>,
}

#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
pub struct PluginResponse {
    pub plugins: Vec<PluginStatus>,
    /// Only for List: each bound hook point's plugin alias or location, loaded or not.
    /// Never its configuration, which can hold secrets.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hooks: Option<BTreeMap<String, String>>,
    /// Only for List: the plugin that receives each attached client's unbound keys.
    /// `None` when the screen did not answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_interceptors: Option<BTreeMap<ClientId, PluginId>>,
}
