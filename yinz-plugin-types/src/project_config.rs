//! Owned success replies for reading and writing a project's configuration.
use crate::configuration::Node;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::PathBuf};

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProjectConfig {
    pub default_branch: Option<String>,
    /// Plugin-owned top-level nodes, excluding the host's `agent_exit` block.
    #[serde(default)]
    pub sections: BTreeMap<String, Node>,
}

impl Default for ProjectConfig {
    fn default() -> Self {
        Self {
            default_branch: Some("main".into()),
            sections: BTreeMap::new(),
        }
    }
}

/// Bare success reply for `ProjectConfigRead` and `ProjectConfigWrite`.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(rename = "ProjectConfigSnapshot"))]
#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub struct Snapshot {
    pub root: PathBuf,
    pub source: Option<String>,
    pub config: ProjectConfig,
    /// A read may report a parse error alongside the original source and default config.
    pub error: Option<String>,
}
