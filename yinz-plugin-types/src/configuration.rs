//! Configuration snapshots and guided edits shared by plugin runtimes.
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Bare success reply for `InspectConfiguration` and `EditConfiguration`.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ConfigurationSnapshot {
    pub revision: String,
    pub catalog: Vec<ConfigurationSetting>,
    pub saved: Vec<Node>,
    /// Effective nodes keyed by the client's ID as a string.
    pub clients: BTreeMap<String, Vec<Node>>,
    pub overrides: Vec<Patch>,
    pub notice: String,
    pub actions: Vec<Node>,
    pub action_properties: BTreeMap<String, BTreeMap<String, ActionPropertyValue>>,
    pub action_children: BTreeMap<String, Vec<Node>>,
    pub sections: Vec<String>,
    pub section_timing: BTreeMap<String, String>,
    /// Node templates keyed by path patterns such as `keybinds/*`.
    pub templates: BTreeMap<String, Vec<Node>>,
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ConfigurationSetting {
    pub name: String,
    pub label: String,
    pub kind: String,
    pub choices: Vec<String>,
    pub minimum: Option<u64>,
    pub maximum: Option<u64>,
    pub help: String,
    pub timing: String,
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ActionPropertyValue {
    String(String),
    Number(serde_json::Number),
    Bool(bool),
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Node {
    pub name: String,
    #[serde(default)]
    pub arguments: Vec<serde_json::Value>,
    #[serde(default)]
    pub properties: BTreeMap<String, serde_json::Value>,
    #[serde(default)]
    pub children: Vec<Node>,
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Patch {
    #[serde(default)]
    pub reset: bool,
    pub path: Vec<String>,
    pub node: Option<Node>,
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(rename = "ConfigurationDestination"))]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Destination {
    Session,
    Permanent,
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(rename = "ConfigurationEdit"))]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Edit {
    pub revision: String,
    pub destination: Destination,
    pub patches: Vec<Patch>,
    #[serde(default)]
    pub reset: Vec<Vec<String>>,
    /// Reply with the configuration this edit would produce, without applying it. The
    /// reply keeps the submitted revision and an empty notice.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub preview: bool,
}
