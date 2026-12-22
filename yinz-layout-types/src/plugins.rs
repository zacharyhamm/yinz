use crate::layout::{RunPlugin, RunPluginLocation, RunPluginOrAlias};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;
use std::path::Path;

pub const DEFAULT_GIT_ENTRY: &str = "main.scm";
pub const MANIFEST_NAME: &str = "plugin.kdl";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PluginEntry {
    Steel,
    Manifest,
    Lua,
    Other,
}

/// Classify the literal selector. Only local resolution can also select a directory.
pub fn plugin_entry(path: &Path) -> PluginEntry {
    let leaf = path
        .as_os_str()
        .as_encoded_bytes()
        .rsplit(|&b| b == b'/')
        .next();
    if leaf == Some(MANIFEST_NAME.as_bytes()) {
        return PluginEntry::Manifest;
    }
    match path.extension().and_then(|ext| ext.to_str()) {
        Some("lua") => PluginEntry::Lua,
        Some("scm" | "ss" | "sld") => PluginEntry::Steel,
        _ => PluginEntry::Other,
    }
}

/// An opaque key, never parsed as a file declaration.
pub fn native_key(tag: &str, path: &Path) -> String {
    use std::fmt::Write;
    let mut key = format!("{tag}:");
    for byte in path.as_os_str().as_encoded_bytes() {
        write!(key, "{byte:02x}").expect("writing to a String");
    }
    key
}

/// Tag used to identify the plugin in layout and config kdl files
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Default, Clone, PartialEq, Eq, Hash, Deserialize, Serialize, PartialOrd, Ord)]
pub struct PluginTag(String);

impl PluginTag {
    pub fn new(url: impl Into<String>) -> Self {
        PluginTag(url.into())
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl From<PluginTag> for String {
    fn from(tag: PluginTag) -> Self {
        tag.0
    }
}

impl fmt::Display for PluginTag {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Presentation policy for a resolved plugin, independent of its launch alias.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PluginPresentation {
    pub tab_bar: bool,
    pub status_bar: bool,
    pub compact_bar: bool,
    pub opening_ripple: bool,
}

impl PluginPresentation {
    /// Whether this is one of the builtin bars, which share a text size.
    pub fn bar(self) -> bool {
        self.tab_bar || self.status_bar || self.compact_bar
    }
}

impl RunPluginOrAlias {
    pub fn presentation(&self) -> PluginPresentation {
        let plugin = match self {
            Self::RunPlugin(plugin) => Some(plugin),
            Self::Alias(alias) => alias.run_plugin.as_ref(),
        };
        let Some(RunPlugin {
            location: RunPluginLocation::Yinz(tag),
            ..
        }) = plugin
        else {
            return PluginPresentation::default();
        };
        match tag.as_str() {
            "tab-bar" => PluginPresentation {
                tab_bar: true,
                ..Default::default()
            },
            "status-bar" => PluginPresentation {
                status_bar: true,
                ..Default::default()
            },
            "compact-bar" => PluginPresentation {
                compact_bar: true,
                ..Default::default()
            },
            "agents" => PluginPresentation {
                opening_ripple: true,
                ..Default::default()
            },
            _ => PluginPresentation::default(),
        }
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Deserialize, Serialize)]
pub struct PluginAliases {
    pub aliases: BTreeMap<String, RunPlugin>,
}

impl PluginAliases {
    pub fn merge(&mut self, other: Self) {
        self.aliases.extend(other.aliases);
    }
    pub fn from_data(aliases: BTreeMap<String, RunPlugin>) -> Self {
        PluginAliases { aliases }
    }
    pub fn list(&self) -> Vec<String> {
        self.aliases.keys().cloned().collect()
    }
}

use std::path::PathBuf;
#[derive(thiserror::Error, Debug, PartialEq)]
pub enum PluginsConfigError {
    #[error("Duplication in plugin tag names is not allowed: '{}'", String::from(.0.clone()))]
    DuplicatePlugins(PluginTag),
    #[error("Invalid repository plugin: {0}")]
    InvalidRepository(String),
    /// The `url::ParseError` variant name.
    #[error("Failed to parse url: {0}")]
    InvalidUrl(String),
    /// The URL in its normalized serialization.
    #[error("Only 'file:', 'yinz:' and 'git://plugin' locations are supported for plugin lookup. '{0}' does not match any of them.")]
    InvalidUrlScheme(String),
    #[error("Could not find plugin at the path: '{0:?}'")]
    InvalidPluginLocation(PathBuf),
    /// The URL in its normalized serialization.
    #[error("remote plugins are not supported ('{0}'): load a local plugin with file:<path>")]
    RemotePluginUnsupported(String),
    #[error(
        "Scheme plugin {0:?} is no longer supported. Migrate to an explicit plugin.kdl manifest"
    )]
    UnsupportedSchemePlugin(String),
    #[error("Lua plugins are no longer supported ({0}). Migrate to plugin.kdl")]
    UnsupportedLuaPlugin(String),
}

#[cfg(test)]
#[path = "unit/plugins.rs"]
mod tests;
