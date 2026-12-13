//! Structured finder input shared by the host and builtin driver.
use serde::{Deserialize, Serialize};

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PickKind {
    Directory,
    File,
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PickOptions {
    pub kind: PickKind,
    pub roots: Option<Vec<String>>,
    pub extensions: Option<Vec<String>>,
    pub hidden: Option<bool>,
    pub timeout_ms: Option<u64>,
}

impl PickOptions {
    pub fn validate(&self) -> Result<(), String> {
        self.validate_with_root_policy(false)
    }

    /// Validate a decoded `Pick(Request)` reply, allowing historical multi-root replies.
    /// New requests and replies use [`Self::validate`].
    pub fn validate_for_request_reply_read(&self) -> Result<(), String> {
        self.validate_with_root_policy(true)
    }

    fn validate_with_root_policy(&self, allow_multiple_roots: bool) -> Result<(), String> {
        if self.roots.as_ref().is_some_and(|roots| {
            roots.is_empty()
                || (!allow_multiple_roots && roots.len() > 1)
                || roots
                    .iter()
                    .any(|root| root.is_empty() || root.contains('\0'))
        }) {
            let message = if allow_multiple_roots {
                "roots must be a nonempty list and each entry must be nonempty and NUL-free"
            } else {
                "roots must contain exactly one nonempty starting path without NUL"
            };
            return Err(message.into());
        }
        if let Some(extensions) = &self.extensions {
            if self.kind == PickKind::Directory {
                return Err("extensions are only supported for file picks".into());
            }
            if extensions.iter().any(|ext| {
                ext.is_empty()
                    || ext.starts_with('.')
                    || ext.contains(['\0', '/', '\\', '*', '?', '[', ']'])
            }) {
                return Err(
                    "extensions must be literal suffixes without leading dots or glob syntax"
                        .into(),
                );
            }
        }
        Ok(())
    }
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum PickCommand {
    Start {
        request_id: String,
        options: PickOptions,
    },
    Cancel {
        request_id: String,
        timeout: bool,
    },
    Request,
    Attach {
        pane_id: crate::data::PaneId,
    },
    Complete {
        result: Result<Option<String>, String>,
    },
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PickResult {
    pub request_id: String,
    pub result: Result<Option<String>, String>,
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PickRequest {
    pub options: PickOptions,
    pub cwd: std::path::PathBuf,
}
