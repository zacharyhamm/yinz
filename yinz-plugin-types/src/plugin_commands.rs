//! Generation-owned named commands. A pipe message without a destination whose name is
//! registered here goes only to the plugin that registered it.
use crate::internal_ids::PluginId;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{LazyLock, PoisonError, RwLock},
};

/// The most commands one plugin can register.
pub const MAX_COMMANDS: usize = 64;
pub const MAX_NAME_BYTES: usize = 64;
pub const MAX_DESCRIPTION_BYTES: usize = 1024;

/// A command that a plugin accepts as a pipe message.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommandInfo {
    /// Two or more parts joined by dots, such as `pr.open`. Each part uses lowercase letters,
    /// digits, `_` or `-`. At most 64 bytes.
    pub name: String,
    /// Plain text of at most 1 KiB. It should state the expected payload.
    pub description: String,
}

struct Registration {
    description: String,
    generation: u64,
    plugin_id: PluginId,
}

static REGISTRY: LazyLock<RwLock<BTreeMap<String, Registration>>> = LazyLock::new(Default::default);

fn validate(commands: &[CommandInfo]) -> Result<(), String> {
    if commands.len() > MAX_COMMANDS {
        return Err(format!(
            "a plugin can register at most {MAX_COMMANDS} commands"
        ));
    }
    let mut names = BTreeSet::new();
    for CommandInfo { name, description } in commands {
        let part = |part: &str| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || b"_-".contains(&c))
        };
        if name.len() > MAX_NAME_BYTES || !name.contains('.') || !name.split('.').all(part) {
            return Err(format!(
                "command name {name:?} must be at most {MAX_NAME_BYTES} bytes, with two or more parts of lowercase letters, digits, underscores or hyphens joined by dots"
            ));
        }
        if description.len() > MAX_DESCRIPTION_BYTES
            || description
                .chars()
                .any(|c| c.is_control() && !matches!(c, '\n' | '\t'))
        {
            return Err(format!(
                "the description of command {name:?} must be plain text of at most {MAX_DESCRIPTION_BYTES} bytes"
            ));
        }
        if !names.insert(name) {
            return Err(format!("command {name:?} is listed more than once"));
        }
    }
    Ok(())
}

/// Replace every command that `generation` has registered. An error changes nothing.
pub fn set(commands: Vec<CommandInfo>, generation: u64, plugin_id: PluginId) -> Result<(), String> {
    validate(&commands)?;
    // The collision check and the replacement share one lock, so no other owner can register
    // a name between them.
    let mut registry = REGISTRY.write().unwrap_or_else(PoisonError::into_inner);
    for CommandInfo { name, .. } in &commands {
        if let Some(owner) = registry
            .get(name)
            .filter(|owner| owner.generation != generation)
        {
            return Err(format!(
                "command {name:?} is already registered by plugin_{}",
                owner.plugin_id
            ));
        }
    }
    registry.retain(|_, owner| owner.generation != generation);
    registry.extend(commands.into_iter().map(|command| {
        (
            command.name,
            Registration {
                description: command.description,
                generation,
                plugin_id,
            },
        )
    }));
    Ok(())
}

/// The plugin that registered `name`.
pub fn owner(name: &str) -> Option<PluginId> {
    REGISTRY
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .get(name)
        .map(|owner| owner.plugin_id)
}

/// The commands registered by `plugin_id`, in name order.
pub fn commands_of(plugin_id: PluginId) -> Vec<CommandInfo> {
    REGISTRY
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .filter(|(_, owner)| owner.plugin_id == plugin_id)
        .map(|(name, owner)| CommandInfo {
            name: name.clone(),
            description: owner.description.clone(),
        })
        .collect()
}

/// Remove the commands of a disposed instance.
pub fn unregister_owner(generation: u64) -> bool {
    let mut registry = REGISTRY.write().unwrap_or_else(PoisonError::into_inner);
    let before = registry.len();
    registry.retain(|_, owner| owner.generation != generation);
    before != registry.len()
}

#[cfg(test)]
#[path = "unit/plugin_commands.rs"]
mod tests;
