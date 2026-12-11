use anyhow::{bail, ensure, Context, Result};
use serde::de::DeserializeOwned;
use serde_json::{json, Map, Value};
use yinz_types::{
    data::{CommandType, PaneId},
    internal_ids::{PluginId, TerminalId},
};

/// The bare success of a granted pane or agent launch, selected by its command.
///
/// Use [`encode_launch_reply`] and [`decode_launch_reply`] to project the
/// canonical JSON, or select the same model with [`crate::decode_typed_reply`].
/// Transport and guest errors use the caller's existing error channel.
/// [`crate::decode_reply`] carries these successes as [`crate::SuccessReply::Json`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LaunchReply {
    /// File, terminal, and ordinary command panes, including a new pane in an existing tab.
    /// A bounded wait can return no identity while queued work is still pending.
    NullableTerminal(Option<TerminalId>),
    /// A command pane launched by `OpenCommandPaneInGitCheckoutNearPlugin`.
    Terminal(TerminalId),
    /// A floating plugin launch. A configured overlay slot can return its existing
    /// identity or acknowledge a new identity while loading is still pending.
    /// A fresh Git load can also acknowledge its identity before placement.
    NullablePlugin(Option<PluginId>),
    /// An explicit in-place plugin launch. A fresh Git load can return the identity
    /// before declaration or placement, and the load can subsequently fail.
    Plugin(PluginId),
    /// A spawned agent. Both nullable keys appear in the JSON record.
    SpawnAgent {
        pane_id: TerminalId,
        branch: Option<String>,
        cwd: Option<String>,
    },
    /// A restarted agent. The ordered command starts with the effective executable.
    RestartAgentPane {
        pane_id: TerminalId,
        session_id: Option<String>,
        command: Vec<String>,
    },
}

use crate::{reply_model, LaunchReplyModel, ReplyModel};

impl LaunchReply {
    pub(crate) fn model(&self) -> LaunchReplyModel {
        match self {
            Self::NullableTerminal(_) => LaunchReplyModel::NullableTerminal,
            Self::Terminal(_) => LaunchReplyModel::Terminal,
            Self::NullablePlugin(_) => LaunchReplyModel::NullablePlugin,
            Self::Plugin(_) => LaunchReplyModel::Plugin,
            Self::SpawnAgent { .. } => LaunchReplyModel::SpawnAgent,
            Self::RestartAgentPane { .. } => LaunchReplyModel::RestartAgentPane,
        }
    }
}

fn reply_kind(kind: &CommandType) -> Result<LaunchReplyModel> {
    match reply_model(kind) {
        ReplyModel::Launch(model) => Ok(model),
        _ => bail!("{kind} has no scoped launch reply"),
    }
}

/// Encode a launch success as bare JSON. The variant must match the command,
/// and a restart command must contain an executable.
pub fn encode_launch_reply(kind: &CommandType, reply: LaunchReply) -> Result<Value> {
    encode(reply_kind(kind)?, reply).with_context(|| format!("encoding {kind} launch reply"))
}

pub(crate) fn encode(kind: LaunchReplyModel, reply: LaunchReply) -> Result<Value> {
    Ok(match (kind, reply) {
        (LaunchReplyModel::NullableTerminal, LaunchReply::NullableTerminal(id)) => {
            json!(id.map(PaneId::Terminal))
        },
        (LaunchReplyModel::Terminal, LaunchReply::Terminal(id)) => json!(PaneId::Terminal(id)),
        (LaunchReplyModel::NullablePlugin, LaunchReply::NullablePlugin(id)) => {
            json!(id.map(PaneId::Plugin))
        },
        (LaunchReplyModel::Plugin, LaunchReply::Plugin(id)) => json!(PaneId::Plugin(id)),
        (
            LaunchReplyModel::SpawnAgent,
            LaunchReply::SpawnAgent {
                pane_id,
                branch,
                cwd,
            },
        ) => json!({"pane_id": PaneId::Terminal(pane_id), "branch": branch, "cwd": cwd}),
        (
            LaunchReplyModel::RestartAgentPane,
            LaunchReply::RestartAgentPane {
                pane_id,
                session_id,
                command,
            },
        ) => {
            ensure!(
                !command.is_empty(),
                "restart command requires an executable"
            );
            json!({"pane_id": PaneId::Terminal(pane_id), "session_id": session_id, "command": command})
        },
        _ => bail!("expected a {kind:?} reply variant"),
    })
}

/// Decode the canonical success for a supported launch command. This validates
/// the selected pane tag, nullability, and the exact keys of the agent records.
/// Missing and unexpected agent fields are named in the error chain.
pub fn decode_launch_reply(kind: &CommandType, value: Value) -> Result<LaunchReply> {
    decode(reply_kind(kind)?, value).with_context(|| format!("decoding {kind} launch reply"))
}

pub(crate) fn decode(kind: LaunchReplyModel, value: Value) -> Result<LaunchReply> {
    Ok(match kind {
        LaunchReplyModel::NullableTerminal => LaunchReply::NullableTerminal(
            (!value.is_null()).then(|| terminal_id(value)).transpose()?,
        ),
        LaunchReplyModel::Terminal => LaunchReply::Terminal(terminal_id(value)?),
        LaunchReplyModel::NullablePlugin => {
            LaunchReply::NullablePlugin((!value.is_null()).then(|| plugin_id(value)).transpose()?)
        },
        LaunchReplyModel::Plugin => LaunchReply::Plugin(plugin_id(value)?),
        LaunchReplyModel::SpawnAgent => decode_agent_record(value, |record| {
            Ok(LaunchReply::SpawnAgent {
                pane_id: terminal_id(take_field(record, "pane_id")?).context("pane_id")?,
                branch: take_field(record, "branch")?,
                cwd: take_field(record, "cwd")?,
            })
        })?,
        LaunchReplyModel::RestartAgentPane => decode_agent_record(value, |record| {
            let command: Vec<String> = take_field(record, "command")?;
            ensure!(
                !command.is_empty(),
                "restart command requires an executable"
            );
            Ok(LaunchReply::RestartAgentPane {
                pane_id: terminal_id(take_field(record, "pane_id")?).context("pane_id")?,
                session_id: take_field(record, "session_id")?,
                command,
            })
        })?,
    })
}

fn pane_id(value: Value) -> Result<PaneId> {
    ensure!(
        value.as_object().is_some_and(|object| object.len() == 1),
        "expected a single tagged pane ID",
    );
    serde_json::from_value(value).context("invalid pane ID")
}

fn terminal_id(value: Value) -> Result<TerminalId> {
    let PaneId::Terminal(id) = pane_id(value)? else {
        bail!("expected a Terminal pane ID");
    };
    Ok(id)
}

fn plugin_id(value: Value) -> Result<PluginId> {
    let PaneId::Plugin(id) = pane_id(value)? else {
        bail!("expected a Plugin pane ID");
    };
    Ok(id)
}

fn decode_agent_record(
    value: Value,
    read_fields: impl FnOnce(&mut Map<String, Value>) -> Result<LaunchReply>,
) -> Result<LaunchReply> {
    let Value::Object(mut record) = value else {
        bail!("expected an agent reply object");
    };
    let reply = read_fields(&mut record)?;
    if let Some(field) = record.keys().next() {
        bail!("unexpected field {field:?}");
    }
    Ok(reply)
}

fn take_field<T: DeserializeOwned>(record: &mut Map<String, Value>, key: &str) -> Result<T> {
    let value = record
        .remove(key)
        .with_context(|| format!("missing {key} field"))?;
    serde_json::from_value(value).with_context(|| format!("invalid {key} field"))
}
