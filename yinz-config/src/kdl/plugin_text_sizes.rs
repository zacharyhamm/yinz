//! The default text size of tiled and floating plugin panes, by plugin.
//!
//! Parsing checks each entry on its own. It never resolves a name or compares entries: a
//! session merges aliases into a parsed configuration, and that configuration must still decode
//! after it is written out. [`resolve`] compares the entries once the plugin directories are known.
use super::*;
use crate::config::{PluginTextSize, PluginTextSizes};
use crate::kdl_parsing_error;
use crate::plugins::PluginConfig;
use yinz_types::input::layout::RunPluginLocation;

pub(super) fn from_kdl(block: &KdlNode) -> Result<PluginTextSizes, ConfigError> {
    if !block.entries().is_empty() {
        return Err(kdl_parsing_error!(
            "plugin_text_sizes accepts only child entries".to_owned(),
            block
        ));
    }
    let children = block.children().ok_or_else(|| {
        kdl_parsing_error!("plugin_text_sizes requires a block".to_owned(), block)
    })?;
    children
        .nodes()
        .iter()
        .map(|node| {
            let name = node.name().value();
            if name.trim().is_empty() {
                return Err(kdl_parsing_error!(
                    "plugin_text_sizes entries require a plugin alias or location".to_owned(),
                    node
                ));
            }
            // Only the text is checked, so the answer is the same wherever it is decoded.
            yinz_runtime::plugin_location::validate_selector_text(name).map_err(|error| {
                kdl_parsing_error!(
                    format!("Invalid plugin_text_sizes entry {name:?}: {error}"),
                    node
                )
            })?;
            let size = match node.entries() {
                [entry] if entry.name().is_none() && node.children().is_none() => entry
                    .value()
                    .as_string()
                    .and_then(PluginTextSize::from_name),
                _ => None,
            };
            let size = size.ok_or_else(|| {
                kdl_parsing_error!(
                    format!(
                        "plugin_text_sizes entry {name:?} takes one size: {}",
                        PluginTextSize::accepted()
                    ),
                    node
                )
            })?;
            Ok((name.to_owned(), size))
        })
        .collect()
}

pub(super) fn to_kdl(sizes: &PluginTextSizes) -> Option<KdlNode> {
    if sizes.is_empty() {
        return None;
    }
    let mut block = KdlNode::new("plugin_text_sizes");
    let mut children = KdlDocument::new();
    for (name, size) in sizes {
        let mut node = KdlNode::new(name.clone());
        node.push(size.name());
        children.nodes_mut().push(node);
    }
    block.set_children(children);
    Some(block)
}

/// The default sizes by the identity the plugin host gives each plugin.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ResolvedPluginTextSizes {
    pub sizes: HashMap<RunPluginLocation, PluginTextSize>,
    /// Entries that name no plugin, and plugins whose entries disagree.
    pub warnings: Vec<String>,
}

/// Look every entry up as the host looks up a launch: the declared path, then `directories` in
/// order. An entry that names no plugin is skipped. A plugin whose entries disagree is normal.
pub fn resolve<'a>(
    entries: &PluginTextSizes,
    aliases: &PluginAliases,
    directories: impl IntoIterator<Item = &'a Path> + Clone,
) -> ResolvedPluginTextSizes {
    let mut resolved = ResolvedPluginTextSizes::default();
    let mut named = BTreeMap::<RunPluginLocation, Vec<(&str, PluginTextSize)>>::new();
    for (name, size) in entries {
        let run = match aliases.aliases.get(name) {
            Some(run) => Ok(run.clone()),
            None => yinz_runtime::plugin_location::run_plugin_from_url(name)
                .map_err(anyhow::Error::from),
        };
        match run.and_then(|run| PluginConfig::select_in(&run, directories.clone())) {
            Ok(plugin) => named
                .entry(plugin.location)
                .or_default()
                .push((name, *size)),
            Err(error) => resolved.warnings.push(format!(
                "Skipping plugin_text_sizes entry {name:?}: {error:#}"
            )),
        }
    }
    for (location, entries) in named {
        let size = entries[0].1;
        let size = if entries.iter().all(|(_, other)| *other == size) {
            size
        } else {
            let names: Vec<_> = entries
                .iter()
                .map(|(name, size)| format!("{name:?} ({})", size.name()))
                .collect();
            resolved.warnings.push(format!(
                "plugin_text_sizes entries disagree about {location}, which stays normal: {}",
                names.join(", ")
            ));
            PluginTextSize::NORMAL
        };
        resolved.sizes.insert(location, size);
    }
    resolved
}

#[cfg(test)]
#[path = "unit/plugin_text_sizes.rs"]
mod tests;
