use yinz_types::data::ConversionError;
use yinz_types::style::Styling;

use {yinz_types::data::LayoutInfo, yinz_types::data::LayoutWithError};

use miette::{Diagnostic, LabeledSpan, NamedSource, SourceCode};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use thiserror::Error;

use super::theme::{Themes, UiConfig};
use crate::kdl::action::NotWritable;
use crate::layout_problems::AwaitedLayouts;
use yinz_runtime::home;
use yinz_runtime::ConfigSearch;
use yinz_types::envs::EnvironmentVariables;
use yinz_types::input::context_menu::ContextMenu;
use yinz_types::input::hooks::Hooks;
use yinz_types::input::keybinds::Keybinds;
use yinz_types::input::layout::RunPluginOrAlias;
use yinz_types::input::options::Options;
use yinz_types::input::web::WebConfig;
use yinz_types::pane_tabs::PaneTabDescriptor;
use yinz_types::structured_render::TextScale;
use {yinz_types::input::plugins::PluginAliases, yinz_types::input::plugins::PluginsConfigError};

pub const DEFAULT_CONFIG_FILE_NAME: &str = "config.kdl";

#[cfg(test)]
#[path = "unit/config_write_test.rs"]
mod config_write_test;

type ConfigResult = Result<Config, ConfigError>;

pub(crate) struct ParsedLayer {
    pub(crate) config: Config,
    pub(crate) layout: LayoutSelections,
    pub(crate) document: kdl::KdlDocument,
}

impl ParsedLayer {
    fn warn_unknown_settings(&self, path: &Path) {
        let unknown = crate::editor::unknown_settings(&self.document);
        if !unknown.is_empty() {
            log::warn!(
                "{}: Ignoring unknown top-level settings: {}",
                path.display(),
                unknown.join(", ")
            );
        }
    }
}

#[derive(Default)]
pub(crate) struct LayoutSelections {
    pub(crate) default_layout: bool,
    pub(crate) layout_dir: bool,
}

impl LayoutSelections {
    fn include(&mut self, layer: Self) {
        self.default_layout |= layer.default_layout;
        self.layout_dir |= layer.layout_dir;
    }
}

/// Explicit settings in a reconfiguration fragment, before merging with inherited values.
#[derive(Debug, Default)]
pub struct ReconfigurationFragment {
    pub axes: [Option<u16>; 2],
    pub axes_only: bool,
    pub has_load_plugins: bool,
}

/// The text size a tiled or floating plugin pane starts with in a native window.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginTextSize(TextScale);

impl PluginTextSize {
    pub const NORMAL: Self = Self(TextScale::NORMAL);
    pub const COMPACT: Self = Self(TextScale::COMPACT);

    pub fn scale(self) -> TextScale {
        self.0
    }

    /// The name written to a configuration. An older Yinz can read the two that are words.
    pub fn name(self) -> String {
        match self {
            Self::NORMAL => "normal".into(),
            Self::COMPACT => "compact".into(),
            Self(scale) => format!("{}%", scale.percent()),
        }
    }

    /// `compact`, `normal` or one of the percentages a pane can have.
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "normal" => Some(Self::NORMAL),
            "compact" => Some(Self::COMPACT),
            _ => TextScale::all()
                .find(|scale| name.strip_suffix('%') == Some(scale.percent().to_string().as_str()))
                .map(Self),
        }
    }

    /// Every size `from_name` takes, for messages.
    pub fn accepted() -> String {
        let percents: Vec<_> = TextScale::all()
            .map(|scale| format!("\"{}%\"", scale.percent()))
            .collect();
        format!("\"compact\", \"normal\", {}", percents.join(", "))
    }
}

/// Default sizes by plugin alias or location, as declared.
pub type PluginTextSizes = BTreeMap<String, PluginTextSize>;

pub type PluginRunners = BTreeMap<String, PluginRunner>;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginRunner {
    pub program: String,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
}

impl Config {
    /// Plugin identity intentionally ignores the launch directory. A configuration
    /// comparison must also detect a new directory for future launches.
    pub fn same_settings(&self, other: &Self) -> bool {
        self == other
            && self
                .plugins
                .aliases
                .values()
                .zip(other.plugins.aliases.values())
                .all(|(left, right)| left.initial_cwd == right.initial_cwd)
    }

    /// Runner definitions are published once per session, independently of client settings.
    pub fn client_settings_changed(&self, other: &Self) -> bool {
        if self.plugin_runners == other.plugin_runners {
            return !self.same_settings(other);
        }
        let mut normalized = self.clone();
        normalized.plugin_runners.clone_from(&other.plugin_runners);
        !normalized.same_settings(other)
    }

    pub fn runner_fragment(fragment: &str) -> Result<(PluginRunners, bool), ConfigError> {
        let doc: kdl::KdlDocument = fragment.parse()?;
        let runners = crate::kdl::runners::parse(&doc)?;
        Ok((
            runners,
            doc.nodes().len() == 1 && doc.get("plugin_runners").is_some(),
        ))
    }
}

/// An attachment can inherit shared background aliases that conflict with
/// its own overlay. The fallback belongs only to that combination of inputs.
#[derive(Debug, Clone, PartialEq)]
pub struct OverlayTabFallback {
    pub(crate) declarations: Vec<PaneTabDescriptor>,
    pub(crate) conflict_locations: Vec<String>,
    pub(crate) shadowed: BTreeMap<usize, PaneTabDescriptor>,
}

/// Main configuration.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Config {
    pub keybinds: Keybinds,
    pub options: Options,
    pub themes: Themes,
    pub plugins: PluginAliases,
    #[serde(default)]
    pub plugin_runners: PluginRunners,
    pub ui: UiConfig,
    pub env: EnvironmentVariables,
    /// Ordered rather than hashed so that serializing the config — and the
    /// snapshot tests that read it back — produce the same bytes every run.
    pub background_plugins: BTreeSet<RunPluginOrAlias>,
    /// Whether the config opted out of the built-in background plugins, so that
    /// serializing and re-parsing doesn't silently restore them.
    pub background_plugins_cleared: bool,
    /// None uses the builtin group; Some replaces it, including an empty list.
    #[serde(default)]
    pub overlay_tab_plugins: Option<Vec<PaneTabDescriptor>>,
    #[serde(skip)]
    pub overlay_tab_fallback: Option<Box<OverlayTabFallback>>,
    /// Entries can name one plugin twice and disagree; see `kdl::plugin_text_sizes`.
    #[serde(default)]
    pub plugin_text_sizes: PluginTextSizes,
    /// The plugin bound to each hook point. Defaults to the shipped `agent_exit` screen; see
    /// `input::hooks`.
    pub hooks: Hooks,
    /// The items a right-click menu offers before its hook plugin has had its say; see
    /// `input::context_menu`.
    pub context_menu: ContextMenu,
    /// Command palette actions that the user wrote; see `crate::macros`.
    #[serde(default)]
    pub macros: crate::macros::Macros,
    /// The mobile web interface; see `input::web`. Read at session start.
    #[serde(default)]
    pub web: WebConfig,
    #[serde(default)]
    pub terminal: yinz_types::input::native_terminal::TerminalConfig,
    /// The theme files that the last load of the theme directory left out. Edits inside a theme
    /// that they may define wait until the file is repaired; see `editor::apply`.
    #[serde(skip)]
    pub skipped_themes: Vec<SkippedTheme>,
}

/// A theme file that could not be loaded, and why.
#[derive(Debug, Clone, PartialEq)]
pub struct SkippedTheme {
    pub path: PathBuf,
    /// Names the file, and the line of a syntax error.
    pub message: String,
}

/// The skipped file to name when the theme `name` is missing: the one named after it, else the
/// first. The names in a file with a syntax error are not known.
fn skipped_theme_file<'a>(paths: impl Iterator<Item = &'a Path>, name: &str) -> Option<usize> {
    let mut first = None;
    for (index, path) in paths.enumerate() {
        if path.file_stem().is_some_and(|stem| stem == name) {
            return Some(index);
        }
        first.get_or_insert(index);
    }
    first
}

impl Config {
    /// The skipped file that probably defines the theme `name`; see [`skipped_theme_file`].
    pub(crate) fn skipped_theme(&self, name: &str) -> Option<&SkippedTheme> {
        let paths = self.skipped_themes.iter().map(|file| file.path.as_path());
        skipped_theme_file(paths, name).map(|index| &self.skipped_themes[index])
    }
}

#[derive(Error, Debug, Serialize, Deserialize)]
pub struct KdlError {
    pub error_message: String,
    #[serde(skip)]
    pub src: Option<NamedSource<String>>,
    pub offset: Option<usize>,
    pub len: Option<usize>,
    pub help_message: Option<String>,
}

impl From<KdlError> for yinz_types::data::LayoutDiagnostic {
    fn from(value: KdlError) -> Self {
        Self {
            error_message: value.error_message,
            offset: value.offset,
            len: value.len,
            help_message: value.help_message,
        }
    }
}
impl From<yinz_types::data::LayoutDiagnostic> for KdlError {
    fn from(value: yinz_types::data::LayoutDiagnostic) -> Self {
        Self {
            error_message: value.error_message,
            offset: value.offset,
            len: value.len,
            help_message: value.help_message,
            src: None,
        }
    }
}

impl Clone for KdlError {
    fn clone(&self) -> Self {
        KdlError {
            error_message: self.error_message.clone(),
            src: None, // NamedSource doesn't implement Clone, so we skip it
            offset: self.offset,
            len: self.len,
            help_message: self.help_message.clone(),
        }
    }
}

impl PartialEq for KdlError {
    fn eq(&self, other: &Self) -> bool {
        // Compare everything except src (which doesn't implement PartialEq)
        self.error_message == other.error_message
            && self.offset == other.offset
            && self.len == other.len
            && self.help_message == other.help_message
    }
}

impl Eq for KdlError {}

impl KdlError {
    /// The file that the error is in, and its line there when that is known.
    pub(crate) fn location(&self) -> Option<(&str, Option<usize>)> {
        let source = self.src.as_ref()?;
        let line = self
            .offset
            .and_then(|offset| source.inner().as_bytes().get(..offset))
            .map(|prefix| {
                1 + prefix
                    .iter()
                    .enumerate()
                    .filter(|&(index, byte)| {
                        *byte == b'\r'
                            || (*byte == b'\n'
                                && index.checked_sub(1).is_none_or(|i| prefix[i] != b'\r'))
                    })
                    .count()
            });
        Some((source.name(), line))
    }
    pub fn add_src(mut self, src_name: String, src_input: String) -> Self {
        self.src = Some(NamedSource::new(src_name, src_input));
        self
    }
}

impl std::fmt::Display for KdlError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> Result<(), std::fmt::Error> {
        write!(f, "Failed to parse Yinz configuration")
    }
}
use std::fmt::Display;

impl Diagnostic for KdlError {
    fn source_code(&self) -> Option<&dyn SourceCode> {
        match self.src.as_ref() {
            Some(src) => Some(src),
            None => None,
        }
    }
    fn help<'a>(&'a self) -> Option<Box<dyn Display + 'a>> {
        match &self.help_message {
            Some(help_message) => Some(Box::new(help_message)),
            None => Some(Box::new(
                "For more information, please see the commented default configuration: `yinz setup --dump-config`".to_string(),
            ))
        }
    }
    fn labels(&self) -> Option<Box<dyn Iterator<Item = LabeledSpan> + '_>> {
        if let (Some(offset), Some(len)) = (self.offset, self.len) {
            let label = LabeledSpan::new(Some(self.error_message.clone()), offset, len);
            Some(Box::new(std::iter::once(label)))
        } else {
            None
        }
    }
}

/// Where in the configuration an action with no KDL spelling was found, and why it has none.
#[derive(Error, Debug)]
pub enum NotWritableIn {
    #[error("keybinding `{key}` in {modes} mode, action {index}: {source}")]
    Keybind {
        modes: String,
        key: String,
        index: usize,
        #[source]
        source: NotWritable,
    },
    #[error("context menu item `{label}`, action {index}: {source}")]
    ContextMenu {
        label: String,
        index: usize,
        #[source]
        source: NotWritable,
    },
}

/// Why `Config::write_config_to_disk` did not write, or refused what it had written.
#[derive(Debug)]
pub struct ConfigWriteError {
    /// The file that could not be written, or `None` when the text itself was refused before
    /// the file was touched.
    pub path: Option<PathBuf>,
    pub reason: String,
}

impl std::fmt::Display for ConfigWriteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.reason)
    }
}

impl std::error::Error for ConfigWriteError {}

#[derive(Error, Debug, Diagnostic)]
pub enum ConfigError {
    // Raw parser errors retain their kind until the caller can attach source context.
    #[error("Deserialization error: {0}")]
    KdlDeserializationError(#[from] kdl::KdlError),
    #[error("KdlDeserialization error: {0}")]
    KdlError(KdlError),
    #[error("Config error: {0}")]
    Std(#[from] Box<dyn std::error::Error>),
    // Io error with path context
    #[error("IoError: {0}, File: {1}")]
    IoPath(io::Error, PathBuf),
    #[error("Cannot read theme directory {1}: {0}. Select or create a readable theme directory and retry.")]
    ThemeDirectory(io::Error, PathBuf),
    // Internal Deserialization Error
    #[error("FromUtf8Error: {0}")]
    FromUtf8(#[from] std::string::FromUtf8Error),
    // Plugins have a semantic error, usually trying to parse two of the same tag
    #[error("PluginsError: {0}")]
    PluginsError(#[from] PluginsConfigError),
    #[error("{0}")]
    ConversionError(#[from] ConversionError),
    #[error("remote layouts are not supported ('{0}'): download the file and pass its local path")]
    RemoteLayoutUnsupported(String),
    #[error("failed to block on async task")]
    Async(#[from] std::io::Error),
    #[error("unsupported configuration format: {0}; use config.kdl")]
    UnsupportedFormat(String),
    #[error("the configuration cannot be written: {0}")]
    NotWritable(#[from] NotWritableIn),
}

impl ConfigError {
    /// A concise diagnostic for logs and stderr, where source-span rendering is unavailable.
    pub fn diagnostic_message(&self) -> String {
        match self {
            Self::KdlError(error) => match error.location() {
                Some((file, Some(line))) => format!("{file}:{line}: {}", error.error_message),
                Some((file, None)) => format!("{file}: {}", error.error_message),
                None => error.error_message.clone(),
            },
            _ => self.to_string(),
        }
    }

    pub(crate) fn diagnostic_message_for_file(&self, path: &Path) -> String {
        if matches!(self, Self::KdlError(error) if error.src.is_some())
            || matches!(self, Self::IoPath(..) | Self::ThemeDirectory(..))
        {
            self.diagnostic_message()
        } else {
            format!("{}: {}", path.display(), self.diagnostic_message())
        }
    }

    pub fn new_kdl_error(error_message: String, offset: usize, len: usize) -> Self {
        ConfigError::KdlError(KdlError {
            error_message,
            src: None,
            offset: Some(offset),
            len: Some(len),
            help_message: None,
        })
    }
    pub fn new_layout_kdl_error(error_message: String, offset: usize, len: usize) -> Self {
        ConfigError::KdlError(KdlError {
            error_message,
            src: None,
            offset: Some(offset),
            len: Some(len),
            help_message: Some(
                "For more information, please see the example layouts: https://github.com/zacharyhamm/yinz/tree/main/example/layouts".to_string(),
            ),
        })
    }
}

/// Merge `fragment`'s top-level nodes into `managed`: a node replaces the one of the same
/// name, unless both have children, in which case the children are merged one level deep. A
/// child replaces the ones with the same name - `agent_exit ""` replaces `agent_exit
/// "file:a/plugin.kdl"` - and a name that the fragment repeats keeps every line of the fragment,
/// because `web` adds up its `allowed_hosts` lines. The loaders read children in document order,
/// so a replaced child moves to the end: the newest write wins.
///
/// Under `keybinds` a child replaces only the keys it names. The positional arguments are part of
/// a block's identity: `shared_except "locked"` and `shared_except "normal" "locked"` are
/// different blocks, and one `keybinds` holds several of each. Blocks of one identity share a key's
/// newest line, and the other saved lines stay, as they do in the running session. A saved
/// `clear-defaults=true` stays as well. A global `unbind` replaces the one with the same keys. The
/// loader applies global unbinds last, so a saved one gives up the keys that a later save binds, in
/// the modes of that block (`lift_global_unbinds`). Shared blocks still apply before mode blocks,
/// whatever the order of the saves.
///
/// A `keybinds` or mode block declaring `clear-defaults=true` is complete by its own account and
/// replaces its namesake whole, so stale blocks from an earlier fragment do not survive under it.
/// See `Config::write_managed_fragment`.
/// Shared blocks and global unbinds that were split retain their source identity for replacements.
pub fn merge_kdl_fragment(managed: &mut kdl::KdlDocument, fragment: &kdl::KdlDocument) {
    use crate::editor::stored_name;

    if let Some(block) = managed.get_mut(crate::editor::EDITS_BLOCK)
        && let Ok(patches) = crate::editor::patches_from_kdl(block)
        && let Ok(normalized) = crate::editor::patches_to_kdl(&patches)
    {
        *block = normalized;
    }
    fn clears_defaults(node: &kdl::KdlNode) -> bool {
        // Lenient on purpose: a non-bool value is rejected when the merged file is parsed.
        node.get("clear-defaults")
            .and_then(|entry| entry.value().as_bool())
            .unwrap_or(false)
    }
    // `KdlEntry`'s own equality includes its whitespace and spelling, so compare the values.
    fn same_keybind_identity(a: &kdl::KdlNode, b: &kdl::KdlNode) -> bool {
        let (Ok(a_source), Ok(b_source)) = (
            crate::editor::keybind_block_source(a),
            crate::editor::keybind_block_source(b),
        ) else {
            // Preserve invalid metadata for the loader to reject before writing.
            return false;
        };
        let a = a_source.as_ref().unwrap_or(a);
        let b = b_source.as_ref().unwrap_or(b);
        fn arguments(node: &kdl::KdlNode) -> impl Iterator<Item = &kdl::KdlValue> {
            node.entries()
                .iter()
                .filter(|entry| entry.name().is_none())
                .map(kdl::KdlEntry::value)
        }
        a.name().value() == b.name().value() && arguments(a).eq(arguments(b))
    }
    /// Whether a new child of `keybinds` replaces its namesakes whole, not only the keys it names.
    fn replaces_keybind_block(block: &kdl::KdlNode) -> bool {
        block.name().value() == "unbind" || clears_defaults(block)
    }
    /// The saved block that can take the lines of `block` without changing what they do in a new
    /// block at the end. The loader applies the blocks in order, each one's unbinds after its
    /// binds, so nothing from there on may name the same keys.
    fn keybind_block_to_join(saved: &[kdl::KdlNode], block: &kdl::KdlNode) -> Option<usize> {
        // A piece of a split block covers fewer modes than its identity says.
        let is_piece =
            |block: &kdl::KdlNode| block.get(crate::editor::KEYBIND_BLOCK_SOURCE).is_some();
        if replaces_keybind_block(block) || is_piece(block) {
            return None;
        }
        let keys = crate::editor::keybind_block_keys(block)?;
        let index = saved
            .iter()
            .rposition(|old| same_keybind_identity(old, block) && !is_piece(old))?;
        let names_a_key = |old: &kdl::KdlNode| {
            crate::editor::keybind_block_keys(old).is_none_or(|named| !named.is_disjoint(&keys))
        };
        // `Normal clear-defaults=true` can follow a `normal` block.
        let is_cleared = saved[index + 1..].iter().any(clears_defaults);
        (!is_cleared && !saved[index..].iter().any(names_a_key)).then_some(index)
    }
    fn merge_keybinds(saved: &mut Vec<kdl::KdlNode>, fragment: &[kdl::KdlNode]) {
        for block in fragment {
            crate::editor::lift_global_unbinds(saved, block);
            if replaces_keybind_block(block) {
                saved.retain(|old| !same_keybind_identity(old, block));
                continue;
            }
            // An invalid block goes to the end whole, for the loader to reject before writing.
            let Some(keys) = crate::editor::keybind_block_keys(block) else {
                continue;
            };
            saved.retain_mut(|old| {
                !same_keybind_identity(old, block) || crate::editor::keep_other_keys(old, &keys)
            });
        }
        // The lines of one fragment add to each other, so they come after all the removals.
        for block in fragment {
            match (keybind_block_to_join(saved, block), block.children()) {
                (Some(index), Some(lines)) => saved[index]
                    .ensure_children()
                    .nodes_mut()
                    .extend_from_slice(lines.nodes()),
                _ => saved.push(block.clone()),
            }
        }
    }
    fn has_child(node: &kdl::KdlNode, name: &str) -> bool {
        node.children()
            .is_some_and(|children| children.get(name).is_some())
    }
    // `ui` holds its flags one level deeper than other blocks, so a write of one flag must keep
    // the others. Returns false when either node is not a block.
    fn merge_flags(target: &mut kdl::KdlNode, node: &kdl::KdlNode) -> bool {
        let (Some(target), Some(flags)) = (target.children_mut().as_mut(), node.children()) else {
            return false;
        };
        for flag in flags.nodes() {
            target
                .nodes_mut()
                .retain(|old| old.name().value() != flag.name().value());
            target.nodes_mut().push(flag.clone());
        }
        true
    }
    fn merge_frames(saved: &mut Vec<kdl::KdlNode>, fragment: &[kdl::KdlNode]) {
        for frames in fragment {
            let is_same = |old: &kdl::KdlNode| old.name().value() == frames.name().value();
            if let Some(old) = saved.iter_mut().find(|old| is_same(old))
                && merge_flags(old, frames)
            {
                continue;
            }
            saved.retain(|old| !is_same(old));
            saved.push(frames.clone());
        }
    }
    // Validate the incoming terminal section before coalescing blocks or aliases.
    // Keep invalid input intact so the final loader rejects it atomically.
    let terminal_nodes: Vec<_> = fragment
        .nodes()
        .iter()
        .filter(|node| node.name().value() == "terminal")
        .collect();
    let invalid_terminal = terminal_nodes.len() > 1
        || terminal_nodes
            .iter()
            .any(|node| crate::kdl::native_terminal::from_kdl(node).is_err());
    if invalid_terminal {
        managed
            .nodes_mut()
            .retain(|node| node.name().value() != "terminal");
        managed
            .nodes_mut()
            .extend(terminal_nodes.into_iter().cloned());
    }
    let invalid_runners = crate::kdl::runners::parse(fragment).is_err();
    if invalid_runners {
        managed
            .nodes_mut()
            .retain(|n| n.name().value() != "plugin_runners");
        managed.nodes_mut().extend(
            fragment
                .nodes()
                .iter()
                .filter(|n| n.name().value() == "plugin_runners")
                .cloned(),
        );
    }
    for node in fragment.nodes() {
        let name = node.name().value();
        if (name == "terminal" && invalid_terminal) || (name == "plugin_runners" && invalid_runners)
        {
            continue;
        }
        if name == crate::editor::EDITS_BLOCK {
            let normalized = crate::editor::patches_from_kdl(node)
                .ok()
                .and_then(|patches| crate::editor::patches_to_kdl(&patches).ok());
            let Some(node) = normalized.as_ref() else {
                // Keep invalid edits intact for validation before writing, including resets.
                managed.nodes_mut().retain(|old| old.name().value() != name);
                managed.nodes_mut().push(node.clone());
                continue;
            };
            for reset in node
                .children()
                .into_iter()
                .flat_map(|d| d.nodes())
                .filter(|n| n.name().value() == "reset")
            {
                let path: Vec<_> = reset
                    .entries()
                    .iter()
                    .filter_map(|e| e.value().as_string().map(str::to_owned))
                    .collect();
                crate::editor::reset_managed_path(managed, &path);
            }
            let target = match managed
                .nodes_mut()
                .iter()
                .position(|n| n.name().value() == name)
            {
                Some(index) => &mut managed.nodes_mut()[index],
                None => {
                    managed.nodes_mut().push(kdl::KdlNode::new(name));
                    let index = managed.nodes().len() - 1;
                    &mut managed.nodes_mut()[index]
                },
            };
            for edit in node.children().into_iter().flat_map(|d| d.nodes()) {
                let path: Vec<_> = edit.entries().iter().map(|e| e.value()).collect();
                target.ensure_children().nodes_mut().retain(|old| {
                    let old_path: Vec<_> = old.entries().iter().map(|e| e.value()).collect();
                    !old_path.starts_with(&path)
                });
                let has_parent = target.ensure_children().nodes().iter().any(|old| {
                    let old_path: Vec<_> = old.entries().iter().map(|e| e.value()).collect();
                    path.starts_with(&old_path)
                });
                if edit.name().value() != "reset" || has_parent {
                    target.ensure_children().nodes_mut().push(edit.clone());
                }
            }
            continue;
        }
        // Legacy writers must supersede edits to the same entries without dropping siblings.
        if let Some(block) = managed
            .nodes_mut()
            .iter_mut()
            .find(|n| n.name().value() == crate::editor::EDITS_BLOCK)
        {
            if name == "keybinds" {
                // Invalid fragments remain intact for the normal loader to reject before writing.
                if let Ok(reconciled) = crate::editor::reconcile_legacy_keybinds(block, node) {
                    *block = reconciled;
                }
            } else {
                let replace_root = node.children().is_none()
                    || clears_defaults(node)
                    || matches!(name, "context_menu" | "overlay_tab_plugins");
                let entries: Vec<_> = node
                    .children()
                    .into_iter()
                    .flat_map(|d| d.nodes())
                    .map(|n| (stored_name(name, n.name().value()), n))
                    .collect();
                let edits = block.ensure_children().nodes_mut();
                for old in edits.iter_mut() {
                    let root = old.get(0).and_then(|entry| entry.value().as_string());
                    if root == Some(name)
                        && old.entries().len() == 1
                        && !replace_root
                        && old.name().value() == "set"
                    {
                        let mut update = kdl::KdlDocument::new();
                        update.nodes_mut().push(node.clone());
                        merge_kdl_fragment(old.ensure_children(), &update);
                    }
                }
                edits.retain_mut(|old| {
                    let path: Vec<_> = old
                        .entries()
                        .iter()
                        .filter_map(|e| e.value().as_string().map(str::to_owned))
                        .collect();
                    if path.first().map(String::as_str) != Some(name) {
                        return true;
                    }
                    if replace_root {
                        return false;
                    }
                    let Some(child) = path.get(1) else {
                        return true;
                    };
                    let written = entries
                        .iter()
                        .find(|(entry, _)| *entry == stored_name(name, child));
                    match (written, path.get(2)) {
                        (None, _) => true,
                        (Some((_, node)), Some(flag)) if name == "ui" => !has_child(node, flag),
                        (Some((_, node)), None) if name == "ui" => old
                            .children_mut()
                            .as_mut()
                            .and_then(|set| set.nodes_mut().first_mut())
                            .is_some_and(|set| merge_flags(set, node)),
                        _ => false,
                    }
                });
            }
        }
        let existing = managed
            .nodes_mut()
            .iter_mut()
            .find(|candidate| candidate.name().value() == name);
        match existing {
            Some(target)
                if node.children().is_some()
                    && target.children().is_some()
                    && !clears_defaults(node)
                    && !matches!(name, "context_menu" | "overlay_tab_plugins") =>
            {
                let saved = target.ensure_children().nodes_mut();
                let children = node.children().map(|c| c.nodes()).unwrap_or_default();
                match name {
                    "keybinds" => merge_keybinds(saved, children),
                    "ui" => merge_frames(saved, children),
                    _ => {
                        saved.retain(|old| {
                            children.iter().all(|child| {
                                stored_name(name, old.name().value())
                                    != stored_name(name, child.name().value())
                            })
                        });
                        saved.extend_from_slice(children);
                    },
                }
            },
            Some(target) => *target = node.clone(),
            None => managed.nodes_mut().push(node.clone()),
        }
    }
    // Parsed final nodes may omit a terminator; appended entries must still be valid KDL.
    managed.fmt();
    if let Some(root) = managed.get_mut("plugin_runners") {
        crate::kdl::runners::quote_strings(root);
    }
    // Edits, macros and terminal image overrides can have user-chosen node names.
    for name in [
        crate::editor::EDITS_BLOCK,
        crate::macros::SECTION,
        "terminal",
    ] {
        if let Some(children) = managed
            .get_mut(name)
            .and_then(|block| block.children_mut().as_mut())
        {
            crate::editor::quote_names(children);
        }
    }
}

fn nonblocking_open_options() -> OpenOptions {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let mut options = File::options();
        options.custom_flags(libc::O_NONBLOCK);
        options
    }
    #[cfg(not(unix))]
    File::options()
}

pub(crate) fn open_config_input(path: &Path) -> io::Result<File> {
    nonblocking_open_options().read(true).open(path)
}

pub(crate) fn require_regular_file(file: &File) -> io::Result<std::fs::Metadata> {
    let metadata = file.metadata()?;
    if metadata.is_file() {
        Ok(metadata)
    } else {
        Err(io::Error::other("not a regular file"))
    }
}

/// Read a config or layout from a regular file. Check the opened descriptor
/// so a file replaced by a FIFO cannot stall the reader.
pub fn read_regular_config(path: &Path) -> io::Result<String> {
    let file = open_config_input(path)?;
    require_regular_file(&file)?;
    io::read_to_string(file)
}

pub(crate) fn layout_open_can_fall_back(path: &Path, error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::NotFound
        || path.metadata().is_ok_and(|metadata| metadata.is_file())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteFailureKind {
    Validation,
    InputIo,
    OutputIo,
}

#[derive(Debug, Error)]
#[error("{diagnostic}")]
pub struct WriteFailure {
    pub kind: WriteFailureKind,
    pub phase: &'static str,
    pub path: PathBuf,
    diagnostic: String,
}

impl WriteFailure {
    pub(crate) fn validation(phase: &'static str, path: &Path, message: impl ToString) -> Self {
        Self {
            kind: WriteFailureKind::Validation,
            phase,
            path: path.into(),
            diagnostic: message.to_string(),
        }
    }
    fn output(phase: &'static str, path: &Path, message: impl ToString) -> Self {
        Self {
            kind: WriteFailureKind::OutputIo,
            ..Self::validation(phase, path, message)
        }
    }
    pub(crate) fn input(phase: &'static str, path: &Path, error: io::Error) -> Self {
        let mut failure = Self::validation(
            phase,
            path,
            format!("Cannot read {}: {error}", path.display()),
        );
        if error.kind() != io::ErrorKind::InvalidData {
            failure.kind = WriteFailureKind::InputIo;
        }
        failure
    }
    pub(crate) fn config(phase: &'static str, path: &Path, error: ConfigError) -> Self {
        match &error {
            ConfigError::IoPath(e, p) | ConfigError::ThemeDirectory(e, p) => {
                let mut failure = Self::validation(phase, p, error.diagnostic_message());
                if e.kind() != io::ErrorKind::InvalidData {
                    failure.kind = WriteFailureKind::InputIo;
                }
                failure
            },
            ConfigError::Async(_) => Self {
                kind: WriteFailureKind::InputIo,
                ..Self::validation(phase, path, error.diagnostic_message_for_file(path))
            },
            ConfigError::KdlError(KdlError {
                src: Some(source), ..
            }) => Self::validation(phase, Path::new(source.name()), error.diagnostic_message()),
            _ => Self::validation(phase, path, error.diagnostic_message_for_file(path)),
        }
    }
    fn recovery(mut self) -> Self {
        self.diagnostic = managed_recovery(self.diagnostic);
        self
    }
}

fn managed_recovery(error: String) -> String {
    format!("{error}. Correct the reported setting or restore a readable regular file at the reported path, then retry.")
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ConfigRead {
    Ordinary,
    Checked,
    Saved,
    /// Compare a loaded action using nonblocking reads and ordinary optional-file fallbacks.
    Transfer,
}

fn named_input_exists(path: &Path) -> Result<bool, ConfigError> {
    match path.symlink_metadata() {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(ConfigError::IoPath(error, path.into())),
    }
}

impl ConfigRead {
    pub(crate) fn reader(self) -> fn(&Path) -> io::Result<String> {
        match self {
            Self::Ordinary => |path| std::fs::read_to_string(path),
            Self::Checked | Self::Saved | Self::Transfer => read_regular_config,
        }
    }

    pub(crate) fn optional_layout_text(self, path: &Path) -> Result<Option<String>, ConfigError> {
        if self == Self::Ordinary {
            return Ok(std::fs::read_to_string(path).ok());
        }

        let path_error = |error| ConfigError::IoPath(error, path.into());
        let file = match open_config_input(path) {
            Ok(file) => file,
            Err(error) if layout_open_can_fall_back(path, &error) => return Ok(None),
            Err(error) => return Err(path_error(error)),
        };
        // An ordinary read ignores a directory in place of optional text. Keep rejecting FIFOs.
        if self == Self::Transfer && file.metadata().map_err(path_error)?.is_dir() {
            return Ok(None);
        }
        require_regular_file(&file).map_err(path_error)?;
        Ok(io::read_to_string(file).ok())
    }

    pub(crate) fn exists(self, path: &Path) -> Result<bool, ConfigError> {
        match self {
            Self::Ordinary => Ok(path.exists()),
            Self::Checked | Self::Saved | Self::Transfer => path
                .try_exists()
                .map_err(|error| ConfigError::IoPath(error, path.into())),
        }
    }
}

impl Config {
    /// Load the config file and its `config.d` drop-ins. Without `config_dir`, `search` finds
    /// the first existing conventional config dir.
    pub fn load(
        config_path: Option<&Path>,
        config_dir: Option<&Path>,
        clean: bool,
        search: &ConfigSearch,
    ) -> ConfigResult {
        Self::load_with(config_path, config_dir, clean, ConfigRead::Ordinary, search)
    }

    /// Read runtime layers from checked regular files, skipping invalid drop-ins.
    pub fn load_checked(
        config_path: Option<&Path>,
        config_dir: Option<&Path>,
        clean: bool,
        search: &ConfigSearch,
    ) -> ConfigResult {
        Self::load_with(config_path, config_dir, clean, ConfigRead::Checked, search)
    }

    /// A live window must retain its working settings if a drop-in fails to parse.
    pub fn reload_window(
        config_path: Option<&Path>,
        config_dir: Option<&Path>,
        clean: bool,
        search: &ConfigSearch,
    ) -> ConfigResult {
        if clean {
            return Config::from_default_assets();
        }
        let config_dir = resolve_config_dir(config_dir, search);
        Self::load_layers(
            config_path,
            config_dir.as_deref(),
            ConfigRead::Checked,
            true,
        )
    }

    /// Resolve paths once while reading the main file selected for named native startup.
    pub fn select_named_config(
        main: Option<&Path>,
        directory: Option<&Path>,
        search: &ConfigSearch,
    ) -> Result<(Config, yinz_runtime::session_checkpoint::NamedConfig), ConfigError> {
        let absolute = |path: &Path| {
            if path.to_str().is_none() {
                return Err(ConfigError::IoPath(
                    io::Error::other("use a UTF-8 representable configuration path and retry"),
                    path.into(),
                ));
            }
            std::path::absolute(path).map_err(|e| ConfigError::IoPath(e, path.into()))
        };
        let dirs = if let Some(directory) = directory {
            vec![absolute(directory)?]
        } else {
            search
                .default_config_dirs()
                .into_iter()
                .flatten()
                .map(|dir| absolute(&dir))
                .collect::<Result<Vec<_>, _>>()?
        };
        let layer_dir = directory
            .map(Path::to_path_buf)
            .or_else(|| search.find_default_config_dir());
        let bootstrap_dir = directory
            .map(Path::to_path_buf)
            .or_else(|| search.user_bootstrap_dir(layer_dir.as_deref()));
        let layer_dir = layer_dir.as_deref().map(absolute).transpose()?;
        let implicit = layer_dir
            .as_ref()
            .map(|dir| dir.join(DEFAULT_CONFIG_FILE_NAME));
        let selected = match main {
            Some(main) => Some(absolute(main)?),
            None => match implicit.as_ref() {
                Some(file) if named_input_exists(file)? => Some(file.clone()),
                _ => None,
            },
        };
        let required = selected.is_some();
        let layers = if main.is_none() {
            layer_dir.or_else(|| dirs.first().cloned())
        } else {
            // An explicit file with no layer directory resolves repositories beside the file.
            layer_dir
        };
        let bootstrap_dir = if required {
            None
        } else {
            bootstrap_dir.as_deref().map(absolute).transpose()?
        };
        let main = selected.or_else(|| {
            bootstrap_dir
                .as_ref()
                .map(|dir| dir.join(DEFAULT_CONFIG_FILE_NAME))
        });
        let mut choice = yinz_runtime::session_checkpoint::NamedConfig {
            candidates: dirs,
            main,
            layers,
            bootstrap_dir,
            required,
        };
        let (config, absent) = Self::load_named_config(&choice)?;
        choice.required = !absent;
        Ok((config, choice))
    }

    pub fn load_named_config(
        choice: &yinz_runtime::session_checkpoint::NamedConfig,
    ) -> Result<(Config, bool), ConfigError> {
        let mut present = choice.required;
        if !present {
            if let Some(dir) = choice.candidates.iter().find(|dir| dir.exists()) {
                let candidate = dir.join(DEFAULT_CONFIG_FILE_NAME);
                if Some(&candidate) != choice.main.as_ref() && named_input_exists(&candidate)? {
                    return Err(ConfigError::IoPath(
                        io::Error::other("configuration selection changed during startup; retry"),
                        candidate,
                    ));
                }
            }
            if let Some(main) = &choice.main {
                present = named_input_exists(main)?;
            }
        }
        let mode = ConfigRead::Checked;
        let config = Self::read_selected_layers(
            choice.main.as_deref().filter(|_| present),
            choice.opening_dir(),
            None,
            mode,
            mode.reader(),
            None,
            false,
        )?
        .0
        .resolve_repositories_in(choice.main.as_deref(), choice.layers.as_deref())?;
        Ok((config, !present))
    }

    pub(crate) fn load_with(
        config_path: Option<&Path>,
        config_dir: Option<&Path>,
        clean: bool,
        mode: ConfigRead,
        search: &ConfigSearch,
    ) -> ConfigResult {
        if clean {
            return Config::from_default_assets();
        }
        let config_dir = resolve_config_dir(config_dir, search);
        Self::load_layers(config_path, config_dir.as_deref(), mode, false)
    }

    /// Read the saved layers using regular files. I/O errors that could affect the
    /// winning configuration make the snapshot indeterminate.
    pub fn load_saved(
        config_path: Option<&Path>,
        config_dir: Option<&Path>,
        search: &ConfigSearch,
    ) -> ConfigResult {
        let mode = ConfigRead::Saved;
        let config_dir = resolve_config_dir(config_dir, search);
        Self::load_layers(config_path, config_dir.as_deref(), mode, false)
    }

    fn load_layers(
        config_path: Option<&Path>,
        config_dir: Option<&Path>,
        mode: ConfigRead,
        strict_overlays: bool,
    ) -> ConfigResult {
        let default_path;
        let main = match (config_path, config_dir) {
            (Some(path), _) => Some(path),
            (None, Some(dir)) => {
                default_path = dir.join(DEFAULT_CONFIG_FILE_NAME);
                mode.exists(&default_path)?
                    .then_some(default_path.as_path())
            },
            (None, None) => None,
        };
        Self::read_selected_layers(
            main,
            config_dir,
            None,
            mode,
            mode.reader(),
            None,
            strict_overlays,
        )?
        .0
        .resolve_repositories_in(config_path, config_dir)
    }

    pub(crate) fn read_primary(
        main: Option<&Path>,
        config_dir: Option<&Path>,
        mode: ConfigRead,
        read_main: impl FnOnce(&Path) -> io::Result<String>,
    ) -> ConfigResult {
        let mut config = Config::from_default_assets()?;
        if let Some(path) = main {
            let layer = Config::read_config_layer(
                path,
                Some(config),
                mode,
                read_main,
                home::get_layout_dir(config_dir.map(Path::to_path_buf)).as_deref(),
            )?;
            layer.warn_unknown_settings(path);
            config = layer.config;
        }
        Ok(config)
    }

    fn read_selected_layers<'a>(
        main: Option<&Path>,
        config_dir: Option<&'a Path>,
        site_dir: Option<&'a Path>,
        mode: ConfigRead,
        read_main: impl FnOnce(&Path) -> io::Result<String>,
        managed_file: Option<&mut Option<ManagedConfigRevision>>,
        strict_overlays: bool,
    ) -> Result<(Config, Option<&'a Path>), ConfigError> {
        // The config *directory*, whichever file is read: the drop-ins hang off it, so a
        // one-off `--config /somewhere/else.kdl` still gets the user's `config.d`, and never
        // `/somewhere/config.d`.
        let overlay_dir = home::get_config_overlay_dir(config_dir.map(Path::to_path_buf));

        let mut config = Self::read_primary(main, config_dir, mode, read_main)?;
        let Some(site) = site_dir else {
            config.load_overlay_dir(overlay_dir.as_deref(), mode, managed_file, strict_overlays)?;
            return Ok((config, config_dir));
        };

        // Keep relative repositories anchored to the layer that supplied them.
        config = config.resolve_repositories_in(main, config_dir)?;
        let site_overlay = home::get_config_overlay_dir(Some(site.to_owned()));
        let site_layout =
            config.load_overlay_dir(site_overlay.as_deref(), mode, None, strict_overlays)?;
        config = config.resolve_repositories_in(main, Some(site))?;
        let user_layout =
            config.load_overlay_dir(overlay_dir.as_deref(), mode, managed_file, strict_overlays)?;

        let layout_name = config.options.default_layout.as_deref();
        let site_supplies_layout = if config.options.layout_dir.is_some()
            && layout_name.is_none_or(|path| !crate::layout::is_layout_path(path))
        {
            site_layout.layout_dir && !user_layout.layout_dir
        } else if layout_name.is_some() {
            site_layout.default_layout && !user_layout.default_layout
        } else {
            // The implicit default searches the user's layouts before the retained site layouts.
            match home::get_layout_dir(config_dir.map(Path::to_path_buf)) {
                Some(layouts) => !mode.exists(&layouts.join("default.kdl"))?,
                None => true,
            }
        };
        let layout_base = if site_supplies_layout {
            Some(site)
        } else {
            config_dir
        };
        Ok((config, layout_base))
    }
}

#[cfg(test)]
use yinz_runtime::consts::CONFIG_OVERLAY_DIR_NAME;
/// The drop-in yinz writes itself, for anything it is asked to persist: `yinz action
/// reconfigure --write`, `yinz action set-hook --write`, a plugin's `reconfigure(kdl, true)`.
/// A person's own config file is never rewritten for those.
pub const MANAGED_CONFIG_FILE_NAME: &str = "yinz-managed.kdl";

/// Exact contents of an atomic managed write, kept out of debug output.
#[derive(Clone, PartialEq, Eq)]
pub struct ManagedConfigRevision(std::sync::Arc<String>);

impl std::fmt::Debug for ManagedConfigRevision {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ManagedConfigRevision")
            .finish_non_exhaustive()
    }
}

/// What the first start writes to a missing `config.kdl`: comments only, no settings. The
/// shipped defaults stay embedded, so a later release's defaults are not shadowed by a copy
/// frozen on disk. The file still has to exist:
///
/// - Its no-clobber creation is the first-run signal. The server launches the setup wizard
///   only when it created this file, so the wizard runs once per config directory.
/// - The config watcher follows `config.d` and the themes directory only while it exists.
/// - It is where a person writes their own settings.
///
/// It must stay valid KDL without nodes: any node here becomes an override of the defaults.
pub const FIRST_RUN_CONFIG: &str = "\
// Yinz configuration.
//
// Settings in this file override Yinz's built-in defaults, which are not copied here.
// Run `yinz setup --dump-config` to print every option with its default value.
//
// Settings saved from inside Yinz (the setup wizard, the configuration plugin or
// `yinz action reconfigure --write`) go to config.d/yinz-managed.kdl, not to this file.
//
// Files in config.d are applied after this file, so a setting or keybinding saved there
// replaces the same one here. A keymap chosen in the setup wizard replaces all keybinds in
// this file. To use this file's setting instead, remove that entry from
// config.d/yinz-managed.kdl.
";

impl Config {
    /// Resolve plugin repository paths against the config dir: `config_dir`, else the one
    /// `search` discovers, else the config file's folder, else the cwd.
    pub fn resolve_plugin_repositories(
        self,
        config_path: Option<&Path>,
        config_dir: Option<&Path>,
        search: &ConfigSearch,
    ) -> ConfigResult {
        let config_dir = resolve_config_dir(config_dir, search);
        self.resolve_repositories_in(config_path, config_dir.as_deref())
    }

    /// [`Self::resolve_plugin_repositories`] with the config dir already resolved.
    pub(crate) fn resolve_repositories_in(
        mut self,
        config_path: Option<&Path>,
        config_dir: Option<&Path>,
    ) -> ConfigResult {
        let base = config_dir
            .map(Path::to_path_buf)
            .or_else(|| config_path.and_then(Path::parent).map(Path::to_path_buf))
            .unwrap_or_else(|| PathBuf::from("."));
        let base = if base.is_absolute() {
            base
        } else {
            std::env::current_dir()
                .map_err(|e| ConfigError::IoPath(e, base.to_path_buf()))?
                .join(base)
        };
        for plugin in self.plugins.aliases.values_mut() {
            if let yinz_types::input::layout::RunPluginLocation::Git(source) = &mut plugin.location
            {
                yinz_runtime::plugin_location::resolve_repository_path(source, &base)?;
            }
        }
        Ok(self)
    }

    /// Management commands must surface malformed drop-ins too.
    pub fn validate_plugin_overlays(
        config_path: Option<&Path>,
        config_dir: Option<&Path>,
        search: &ConfigSearch,
    ) -> Result<(), ConfigError> {
        let config_dir = resolve_config_dir(config_dir, search);
        let base_path = config_path.map(Path::to_path_buf).or_else(|| {
            config_dir
                .as_ref()
                .map(|dir| dir.join(DEFAULT_CONFIG_FILE_NAME))
                .filter(|path| path.exists())
        });
        let mut config = Self::from_default_assets()?;
        if let Some(path) = base_path {
            config = Self::from_path_in(
                &path,
                Some(config),
                home::get_layout_dir(config_dir.clone()).as_deref(),
            )?;
        }
        let directory = home::get_config_overlay_dir(config_dir.clone());
        if let Some(directory) = directory.filter(|path| path.exists()) {
            let mut paths = Vec::new();
            for entry in std::fs::read_dir(&directory)
                .map_err(|e| ConfigError::IoPath(e, directory.clone()))?
            {
                let path = entry
                    .map_err(|e| ConfigError::IoPath(e, directory.clone()))?
                    .path();
                if path.is_file()
                    && path.extension().and_then(|value| value.to_str()) == Some("kdl")
                {
                    paths.push(path);
                }
            }
            paths.sort();
            for path in paths {
                let text = std::fs::read_to_string(&path)
                    .map_err(|e| ConfigError::IoPath(e, path.clone()))?;
                if crate::editor::edits_themes(&text) {
                    // A later drop-in can still select another theme.
                    preload_themes_with(
                        &mut config,
                        None,
                        config_dir.clone(),
                        ConfigRead::Ordinary,
                    )?;
                }
                config = Self::from_path_in(
                    &path,
                    Some(config),
                    home::get_layout_dir(config_dir.clone()).as_deref(),
                )?;
            }
        }
        Ok(())
    }

    /// Layer every `*.kdl` in `overlay_dir` over `self`, in file-name order, the way a config
    /// file is layered over the defaults. A drop-in that does not parse is logged and skipped
    /// rather than failing the whole config: a bad managed write must not brick the session.
    /// `None`, or a folder that is not there, is no overlay.
    pub fn with_overlay_dir(mut self, overlay_dir: Option<&Path>) -> Config {
        if let Err(error) = self.load_overlay_dir(overlay_dir, ConfigRead::Ordinary, None, false) {
            log::error!(
                "Failed to load config drop-ins: {}",
                error.diagnostic_message()
            );
        }
        self
    }

    fn load_overlay_dir(
        &mut self,
        overlay_dir: Option<&Path>,
        mode: ConfigRead,
        mut managed_file: Option<&mut Option<ManagedConfigRevision>>,
        strict_overlays: bool,
    ) -> Result<LayoutSelections, ConfigError> {
        let Some(overlay_dir) = overlay_dir else {
            return Ok(LayoutSelections::default());
        };
        let require_read = strict_overlays || mode == ConfigRead::Saved;
        let entries = match std::fs::read_dir(overlay_dir) {
            Ok(entries) => entries,
            Err(error) if require_read && error.kind() != io::ErrorKind::NotFound => {
                return Err(ConfigError::IoPath(error, overlay_dir.into()));
            },
            Err(_) => return Ok(LayoutSelections::default()),
        };
        let mut paths = Vec::new();
        for entry in entries {
            let path = match entry {
                Ok(entry) => entry.path(),
                Err(error) if require_read => {
                    return Err(ConfigError::IoPath(error, overlay_dir.into()));
                },
                Err(_) => continue,
            };
            if path.extension().and_then(|ext| ext.to_str()) != Some("kdl") {
                continue;
            }
            match path.metadata() {
                Ok(metadata) if metadata.is_file() => paths.push(path),
                Err(error) if require_read => {
                    return Err(ConfigError::IoPath(error, path));
                },
                _ => {},
            }
        }
        paths.sort();
        let read = mode.reader();
        let mut layout = LayoutSelections::default();
        for path in paths {
            let text = match read(&path) {
                Ok(text) => text,
                Err(error) if require_read => {
                    return Err(ConfigError::IoPath(error, path));
                },
                Err(e) => {
                    log::error!("Skipping config drop-in {}: {}", path.display(), e);
                    continue;
                },
            };
            // Leaf edits to a directory theme need that definition before overlay parsing. The
            // selection is checked once all layers are read: here it would drop the settings.
            let mut base = self.clone();
            let edits_themes = crate::editor::edits_themes(&text);
            if edits_themes
                && let Err(error) = preload_themes_with(
                    &mut base,
                    None,
                    overlay_dir.parent().map(Path::to_path_buf),
                    mode,
                )
            {
                if strict_overlays
                    || require_read
                        && matches!(
                            error,
                            ConfigError::IoPath(..) | ConfigError::ThemeDirectory(..)
                        )
                {
                    return Err(error);
                }
                log::error!(
                    "Cannot load themes for {}: {}",
                    path.display(),
                    error.diagnostic_message()
                );
                continue;
            }
            let revision = (managed_file.is_some()
                && path
                    .file_name()
                    .is_some_and(|name| name == MANAGED_CONFIG_FILE_NAME))
            .then(|| ManagedConfigRevision(std::sync::Arc::new(text.clone())));
            let layout_dir = home::get_layout_dir(overlay_dir.parent().map(Path::to_path_buf));
            let edits = edits_themes.then(|| text.clone());
            match Config::parse_layer_text(&path, text, Some(base), mode, layout_dir.as_deref()) {
                Ok(layer) => {
                    layer.warn_unknown_settings(&path);
                    let held = edits
                        .map(|text| crate::editor::held_themes_in(&layer.config, &text))
                        .unwrap_or_default();
                    if !held.is_empty() {
                        log::error!(
                            "Edits of themes in config drop-in {} wait for a theme file to be repaired: {}",
                            path.display(),
                            held.join("; ")
                        );
                    }
                    *self = layer.config;
                    layout.include(layer.layout);
                    if let Some(revision) = revision
                        && let Some(observed) = &mut managed_file
                    {
                        **observed = Some(revision);
                    }
                },
                Err(error) if strict_overlays => return Err(error),
                Err(error @ ConfigError::IoPath(..)) if require_read => {
                    return Err(error);
                },
                Err(error) => log::error!(
                    "Skipping config drop-in {}",
                    error.diagnostic_message_for_file(&path)
                ),
            }
        }
        Ok(layout)
    }

    /// Inspect explicit startup axes in a reconfigure fragment, without inherited values.
    pub fn startup_axes_in_fragment(
        fragment: &str,
    ) -> Result<([Option<u16>; 2], bool), ConfigError> {
        let inspected = Self::inspect_reconfiguration(fragment)?;
        Ok((inspected.axes, inspected.axes_only))
    }

    /// Inspect the submitted nodes. Full validation still happens when applying the fragment.
    pub fn inspect_reconfiguration(fragment: &str) -> Result<ReconfigurationFragment, ConfigError> {
        let doc: kdl::KdlDocument = fragment.parse()?;
        let mut inspected = ReconfigurationFragment {
            has_load_plugins: doc
                .nodes()
                .iter()
                .any(|node| node.name().value() == "load_plugins"),
            ..Default::default()
        };
        let mut blocks = doc
            .nodes()
            .iter()
            .filter(|node| node.name().value() == "terminal");
        let Some(block) = blocks.next() else {
            return Ok(inspected);
        };
        if blocks.next().is_some() {
            // Keep the ordinary duplicate-block validation and diagnostic.
            return Self::from_kdl(fragment, None).map(|_| inspected);
        }
        let terminal = crate::kdl::native_terminal::from_kdl(block)?;
        inspected.axes = [terminal.initial_columns, terminal.initial_rows];
        inspected.axes_only = inspected.axes != [None, None]
            && doc.nodes().len() == 1
            && block.children().is_some_and(|children| {
                children
                    .nodes()
                    .iter()
                    .all(|node| matches!(node.name().value(), "initial_columns" | "initial_rows"))
            });
        Ok(inspected)
    }

    /// Persist a KDL `fragment` into `<overlay_dir>/yinz-managed.kdl`, and answer the path.
    ///
    /// The fragment is merged into what the file already holds by node: a top-level node
    /// replaces the one of the same name - `mouse_mode false` sets that one option - except
    /// that where both have children the children are merged by name, one level deep, so
    /// `hooks { agent_exit "" }` unbinds one point and leaves the others. A `keybinds` mode
    /// or shared block replaces only the keys it names, so saving one binding keeps the ones
    /// saved before it; a mode block with `clear-defaults=true` replaces that mode, and a
    /// `keybinds clear-defaults=true` block is a complete keymap and replaces
    /// the whole block. See `merge_kdl_fragment`. The merged file is parsed over the
    /// defaults before anything is written, and the write is atomic, so the file on disk is
    /// always one the loader accepts.
    pub fn write_managed_fragment(overlay_dir: &Path, fragment: &str) -> Result<PathBuf, String> {
        Self::write_managed_fragment_with_revision(overlay_dir, fragment).map(|(path, _)| path)
    }

    pub fn write_managed_fragment_with_revision(
        overlay_dir: &Path,
        fragment: &str,
    ) -> Result<(PathBuf, ManagedConfigRevision), String> {
        Self::write_managed_fragment_typed(overlay_dir, fragment).map_err(|e| e.to_string())
    }

    pub fn write_managed_fragment_typed(
        overlay_dir: &Path,
        fragment: &str,
    ) -> Result<(PathBuf, ManagedConfigRevision), WriteFailure> {
        Self::write_managed_fragment_impl(overlay_dir, fragment, true, None, || Ok(()))
    }

    /// Try to write a managed fragment without waiting for another writer's file lock.
    /// Check `guard` under the lock just before replacement; rejection leaves the file unchanged.
    pub fn try_write_managed_fragment_guarded(
        overlay_dir: &Path,
        fragment: &str,
        guard: impl FnOnce() -> Result<(), String>,
    ) -> Result<PathBuf, String> {
        Self::write_managed_fragment_impl(overlay_dir, fragment, false, None, guard)
            .map(|(path, _)| path)
            .map_err(|e| e.to_string())
    }

    pub fn try_write_editor_fragment(
        overlay_dir: &Path,
        fragment: &str,
        base: Config,
        guard: impl FnOnce() -> Result<(), String>,
    ) -> Result<PathBuf, String> {
        Self::write_managed_fragment_impl(overlay_dir, fragment, false, Some(base), guard)
            .map(|(path, _)| path)
            .map_err(|e| e.to_string())
    }

    fn write_managed_fragment_impl(
        overlay_dir: &Path,
        fragment: &str,
        wait_for_lock: bool,
        base: Option<Config>,
        guard: impl FnOnce() -> Result<(), String>,
    ) -> Result<(PathBuf, ManagedConfigRevision), WriteFailure> {
        use kdl::KdlDocument;
        use std::io::Write;
        let path = overlay_dir.join(MANAGED_CONFIG_FILE_NAME);
        let fragment: KdlDocument = fragment.parse().map_err(|e: kdl::KdlError| {
            WriteFailure::validation(
                "fragment",
                &path,
                format!("the config fragment is not valid KDL: {e}"),
            )
        })?;
        crate::kdl::runners::parse(&fragment)
            .map_err(|e| WriteFailure::config("fragment", &path, e))?;
        std::fs::create_dir_all(overlay_dir).map_err(|e| {
            WriteFailure::output(
                "directory",
                overlay_dir,
                format!("failed to create {}: {e}", overlay_dir.display()),
            )
        })?;
        // Serialize the read/merge/write across sessions. Keep the lock inode after use.
        let lock_path = overlay_dir.join(format!(".{MANAGED_CONFIG_FILE_NAME}.lock"));
        let lock_error = |error| {
            WriteFailure::output("lock",&lock_path,format!(
                "Cannot use managed configuration lock {}: {error}. Restore a usable regular lock file at that path, then retry.",
                lock_path.display()
            ))
        };
        let lock = nonblocking_open_options()
            .write(true)
            .create(true)
            .truncate(false)
            .open(&lock_path)
            .map_err(lock_error)?;
        require_regular_file(&lock).map_err(lock_error)?;
        if wait_for_lock {
            lock.lock().map_err(lock_error)?;
        } else {
            lock.try_lock().map_err(|e| match e {
                std::fs::TryLockError::WouldBlock => WriteFailure::output(
                    "lock",
                    &lock_path,
                    "Configuration is busy; try saving again",
                ),
                std::fs::TryLockError::Error(e) => lock_error(e),
            })?;
        }
        let mode = ConfigRead::Saved;
        let mut managed: KdlDocument = match mode.reader()(&path) {
            Ok(text) => text.parse().map_err(|e: kdl::KdlError| {
                WriteFailure::validation(
                    "managed",
                    &path,
                    format!(
                        "{} is not valid KDL; fix or remove it before yinz can write to it: {e}",
                        path.display()
                    ),
                )
            })?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => KdlDocument::new(),
            Err(e) => {
                return Err(WriteFailure::input("managed", &path, e).recovery());
            },
        };
        merge_kdl_fragment(&mut managed, &fragment);
        let text = managed.to_string();
        let defaults = match base {
            Some(base) => base,
            None if managed.get(crate::editor::EDITS_BLOCK).is_some() => {
                crate::editor::Disk::read_with(None, overlay_dir.parent(), mode)
                    .and_then(|disk| disk.preview_with(&[], &[], mode))
                    .map_err(WriteFailure::recovery)?
                    .2
            },
            None => Config::from_default_assets()
                .map_err(|e| WriteFailure::config("defaults", &path, e))?,
        };
        crate::editor::refuse_held_fragment(&defaults, &fragment.to_string())
            .map_err(|e| WriteFailure::validation("edits", &path, e))?;
        let layout_dir = home::get_layout_dir(overlay_dir.parent().map(Path::to_path_buf));
        Config::from_kdl_with(&text, Some(defaults), mode, layout_dir.as_deref()).map_err(
            |error| {
                let mut failure = WriteFailure::config("merged", &path, error);
                failure.diagnostic = format!(
                    "The merged configuration would not load. {}",
                    failure.diagnostic
                );
                failure.recovery()
            },
        )?;
        let mut tmp = tempfile::NamedTempFile::new_in(overlay_dir).map_err(|e| {
            WriteFailure::output(
                "stage",
                &path,
                format!("failed to stage {}: {e}", path.display()),
            )
        })?;
        tmp.write_all(text.as_bytes())
            .and_then(|_| tmp.as_file().sync_all())
            .map_err(|e| {
                WriteFailure::output(
                    "write",
                    &path,
                    format!("failed to write {}: {e}", path.display()),
                )
            })?;
        guard().map_err(|e| WriteFailure::validation("guard", &path, e))?;
        tmp.persist(&path).map_err(|e| {
            WriteFailure::output(
                "replace",
                &path,
                format!("failed to replace {}: {e}", path.display()),
            )
        })?;
        Ok((path, ManagedConfigRevision(std::sync::Arc::new(text))))
    }

    pub fn terminal_theme_config(
        &self,
        name: Option<&String>,
    ) -> Option<yinz_types::style::TerminalTheme> {
        self.themes
            .get_theme(name.map(String::as_str).unwrap_or("default"))
            .and_then(|theme| theme.terminal)
    }

    pub fn theme_config(&self, theme_name: Option<&String>) -> Option<Styling> {
        match &theme_name {
            Some(theme_name) => self.themes.get_theme(theme_name).map(|theme| theme.palette),
            None => self.themes.get_theme("default").map(|theme| theme.palette),
        }
    }
    /// Gets default configuration from assets
    pub fn from_default_assets() -> ConfigResult {
        let cfg = String::from_utf8(crate::assets::DEFAULT_CONFIG.to_vec())?;
        match Self::from_kdl(&cfg, None) {
            Ok(config) => Ok(config),
            Err(ConfigError::KdlError(kdl_error)) => Err(ConfigError::KdlError(
                kdl_error.add_src("Default built-in-configuration".into(), cfg),
            )),
            Err(e) => Err(e),
        }
    }
    /// Parse one config file with no config dir; see [`Config::from_kdl`].
    pub fn from_path(path: &Path, default_config: Option<Config>) -> ConfigResult {
        Self::from_path_in(path, default_config, None)
    }

    /// Parse one config file whose named layouts resolve against `layout_dir`; see
    /// [`Config::from_kdl_in`].
    pub fn from_path_in(
        path: &Path,
        default_config: Option<Config>,
        layout_dir: Option<&Path>,
    ) -> ConfigResult {
        let mode = ConfigRead::Ordinary;
        let layer = Self::read_config_layer(path, default_config, mode, mode.reader(), layout_dir)?;
        layer.warn_unknown_settings(path);
        Ok(layer.config)
    }

    /// Validate the main file for setup without logging the same warnings again.
    pub fn check_file(path: &Path, layout_dir: Option<&Path>) -> Result<Vec<String>, ConfigError> {
        let mode = ConfigRead::Ordinary;
        let defaults = Self::from_default_assets()?;
        let layer = Self::read_config_layer(path, Some(defaults), mode, mode.reader(), layout_dir)?;
        Ok(crate::editor::unknown_settings(&layer.document))
    }

    fn read_config_layer(
        path: &Path,
        default_config: Option<Config>,
        mode: ConfigRead,
        read: impl FnOnce(&Path) -> io::Result<String>,
        layout_dir: Option<&Path>,
    ) -> Result<ParsedLayer, ConfigError> {
        if path.extension().and_then(|extension| extension.to_str()) == Some("lua") {
            return Err(ConfigError::UnsupportedFormat(
                "Lua configuration is no longer supported".into(),
            ));
        }
        let kdl_config = read(path).map_err(|error| ConfigError::IoPath(error, path.into()))?;
        Self::parse_layer_text(path, kdl_config, default_config, mode, layout_dir)
    }

    pub(crate) fn from_file_text(
        path: &Path,
        kdl_config: String,
        default_config: Option<Config>,
        mode: ConfigRead,
        layout_dir: Option<&Path>,
    ) -> ConfigResult {
        Self::parse_layer_text(path, kdl_config, default_config, mode, layout_dir)
            .map(|layer| layer.config)
    }

    fn parse_layer_text(
        path: &Path,
        kdl_config: String,
        default_config: Option<Config>,
        mode: ConfigRead,
        layout_dir: Option<&Path>,
    ) -> Result<ParsedLayer, ConfigError> {
        match Config::parse_config_layer(
            &kdl_config,
            default_config,
            mode,
            layout_dir,
            crate::kdl::OverlayResolution::Immediate,
        ) {
            Ok(layer) => Ok(layer),
            Err(ConfigError::KdlDeserializationError(kdl_error)) => {
                let error_message = match kdl_error.kind {
                    kdl::KdlErrorKind::Context("valid node terminator") => {
                        format!("Failed to deserialize KDL node. \nPossible reasons:\n{}\n{}\n{}\n{}",
                        "- Missing `;` after a node name, eg. { node; another_node; }",
                        "- Missing quotations (\") around an argument node eg. { first_node \"argument_node\"; }",
                        "- Missing an equal sign (=) between node arguments on a title line. eg. argument=\"value\"",
                        "- Found an extraneous equal sign (=) between node child arguments and their values. eg. { argument=\"value\" }")
                    },
                    _ => kdl_error
                        .help
                        .map_or_else(|| kdl_error.to_string(), String::from),
                };
                let kdl_error = KdlError {
                    error_message,
                    src: Some(NamedSource::new(
                        path.as_os_str().to_string_lossy(),
                        kdl_config,
                    )),
                    offset: Some(kdl_error.span.offset()),
                    len: Some(kdl_error.span.len()),
                    help_message: None,
                };
                Err(ConfigError::KdlError(kdl_error))
            },
            Err(ConfigError::KdlError(kdl_error)) => Err(ConfigError::KdlError(
                kdl_error.add_src(path.as_os_str().to_string_lossy().to_string(), kdl_config),
            )),
            Err(e) => Err(e),
        }
    }

    /// The main config file of a session: the explicit one, else `config.kdl` in the explicit
    /// config dir or in the user's own ([`ConfigSearch::user_config_dir`]). Neither the file nor
    /// its directory has to exist, and this creates neither.
    pub fn config_file_path(
        config_path: Option<&Path>,
        config_dir: Option<&Path>,
        search: &ConfigSearch,
    ) -> Option<PathBuf> {
        config_path.map(Path::to_path_buf).or_else(|| {
            config_dir
                .map(Path::to_path_buf)
                .or_else(|| search.user_config_dir())
                .map(|config_dir| config_dir.join(DEFAULT_CONFIG_FILE_NAME))
        })
    }
    /// Write `config` - this configuration's own text, from `Config::to_string` - to
    /// `config_file_path`, backing the existing file up first. Refused before the file is
    /// touched when the text does not load back as this configuration's keybindings and
    /// context menu. Stage and validate the replacement before publishing it atomically.
    pub fn write_config_to_disk(
        &self,
        config: String,
        config_file_path: &Path,
    ) -> Result<Config, ConfigWriteError> {
        let at = |path: &Path, reason: String| ConfigWriteError {
            path: Some(path.to_path_buf()),
            reason,
        };
        let parsed_config = Config::from_kdl(&config, None).map_err(|e| ConfigWriteError {
            path: None,
            reason: format!("the configuration text does not parse: {e}"),
        })?;
        // Two parses of the same text agree whatever the serializer left out; only the source
        // can say what it should have said.
        self.keybinds_survive_the_written_form(&parsed_config)
            .map_err(|reason| at(config_file_path, reason))?;
        // Preserve symlink-based dotfile setups. A dangling link is an error, not a file
        // to replace with a new, unrelated configuration.
        let config_file_path = match std::fs::symlink_metadata(config_file_path) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                std::fs::canonicalize(config_file_path).map_err(|e| {
                    at(
                        config_file_path,
                        format!("failed to resolve config link: {e}"),
                    )
                })?
            },
            Ok(_) => config_file_path.to_path_buf(),
            Err(e) if e.kind() == io::ErrorKind::NotFound => config_file_path.to_path_buf(),
            Err(e) => {
                return Err(at(
                    config_file_path,
                    format!("failed to inspect config: {e}"),
                ))
            },
        };
        // Atomic replacement needs directory access, but saving must also honor file write access.
        match std::fs::OpenOptions::new()
            .write(true)
            .open(&config_file_path)
        {
            Ok(_) => {},
            Err(e) if e.kind() == io::ErrorKind::NotFound => {},
            Err(e) => {
                return Err(at(
                    &config_file_path,
                    format!("failed to open config for writing: {e}"),
                ))
            },
        }
        let backed_up_file_name =
            Config::backup_current_config(&config_file_path).map_err(|path| ConfigWriteError {
                reason: "failed to back up the current configuration".to_owned(),
                path,
            })?;
        let config = match backed_up_file_name {
            Some(backed_up_file_name) => {
                format!(
                    "{}{}",
                    Config::autogen_config_message(backed_up_file_name),
                    config
                )
            },
            None => config,
        };
        let staged = Self::stage_config(&config_file_path, &config).map_err(|e| {
            at(
                &config_file_path,
                format!("failed to write the configuration: {e}"),
            )
        })?;
        let written_config = std::fs::read_to_string(staged.path()).map_err(|e| {
            at(
                &config_file_path,
                format!("failed to read the written configuration back: {e}"),
            )
        })?;
        let parsed_written_config = Config::from_kdl(&written_config, None).map_err(|e| {
            at(
                &config_file_path,
                format!("the written configuration does not parse: {e}"),
            )
        })?;
        if parsed_written_config == parsed_config {
            staged.persist(&config_file_path).map_err(|e| {
                at(
                    &config_file_path,
                    format!("failed to replace the configuration: {e}"),
                )
            })?;
            Ok(parsed_config)
        } else {
            Err(at(
                &config_file_path,
                "the configuration was corrupted when written to disk".to_owned(),
            ))
        }
    }

    /// Whether every keybinding and context menu item in this configuration is in `parsed`,
    /// the parse of its written form, and nothing else is. `Err` names the first binding that
    /// differs. Layouts are compared after the normalization a `NewTab` binding needs (see the
    /// helpers), which leaves every other action untouched.
    fn keybinds_survive_the_written_form(&self, parsed: &Config) -> Result<(), String> {
        use yinz_types::input::actions::Action;

        use {
            yinz_types::input::layout::FloatingPaneLayout,
            yinz_types::input::layout::TiledPaneLayout,
        };

        // The plugin wire represents an unspecified border as false and carries no pane
        // colours at all, so neither can be compared after an action has crossed it.
        fn normalize_tiled(layout: &mut TiledPaneLayout) {
            if layout.borderless == Some(false) {
                layout.borderless = None;
            }
            layout.default_fg = None;
            layout.default_bg = None;
            for child in &mut layout.children {
                normalize_tiled(child);
            }
        }

        fn normalize_floating(layout: &mut FloatingPaneLayout) {
            layout.default_fg = None;
            layout.default_bg = None;
        }

        // A binding built over the plugin wire can carry a name or cwd and no layout at all;
        // it loads the default layout when it runs, which is exactly what its saved text
        // (`NewTab { name "x" }`) does, except that parsing that text loads the layout eagerly.
        fn implicit_default(action: &Action) -> bool {
            match action {
                Action::NewTab {
                    layout_source: None,
                    tiled_layout: None,
                    floating_layouts,
                    swap_tiled_layouts,
                    swap_floating_layouts,
                    ..
                } => {
                    floating_layouts.is_empty()
                        && swap_tiled_layouts.as_ref().is_none_or(Vec::is_empty)
                        && swap_floating_layouts.as_ref().is_none_or(Vec::is_empty)
                },
                _ => false,
            }
        }

        fn normalized(action: &Action, strip_layout: bool) -> Action {
            let mut action = action.clone();
            if let Action::NewTab {
                layout_source,
                tiled_layout,
                floating_layouts,
                swap_tiled_layouts,
                swap_floating_layouts,
                ..
            } = &mut action
            {
                if layout_source.is_some() || strip_layout {
                    // Only the reference is written; the file it names is the layout's
                    // source of truth, so its current contents are not the binding's state.
                    *tiled_layout = None;
                    floating_layouts.clear();
                    *swap_tiled_layouts = None;
                    *swap_floating_layouts = None;
                    return action;
                }
                if let Some(layout) = tiled_layout {
                    normalize_tiled(layout);
                }
                floating_layouts.iter_mut().for_each(normalize_floating);
                if let Some(layouts) = swap_tiled_layouts {
                    for (constraints, _) in layouts {
                        for layout in constraints.values_mut() {
                            normalize_tiled(layout);
                        }
                    }
                }
                if let Some(layouts) = swap_floating_layouts {
                    for (constraints, _) in layouts {
                        for layouts in constraints.values_mut() {
                            layouts.iter_mut().for_each(normalize_floating);
                        }
                    }
                }
                // Clients predating the IPC presence flags send no record of empty lists.
                if swap_tiled_layouts.as_ref().is_some_and(Vec::is_empty) {
                    *swap_tiled_layouts = None;
                }
                if swap_floating_layouts.as_ref().is_some_and(Vec::is_empty) {
                    *swap_floating_layouts = None;
                }
            }
            action
        }

        // Check both directions, including each action's position within its binding.
        for (source, destination) in [(self, parsed), (parsed, self)] {
            for (mode, bindings) in &source.keybinds.0 {
                for (key, actions) in bindings {
                    for (index, action) in actions.iter().enumerate() {
                        let counterpart = destination
                            .keybinds
                            .0
                            .get(mode)
                            .and_then(|bindings| bindings.get(key))
                            .and_then(|actions| actions.get(index));
                        let strip_layout =
                            implicit_default(action) || counterpart.is_some_and(implicit_default);
                        let expected = normalized(action, strip_layout);
                        let found = counterpart.map(|a| normalized(a, strip_layout));
                        if found.as_ref() != Some(&expected) {
                            let hint = if matches!(action, Action::NewTab { .. }) {
                                " If the default layout changed on disk, save or touch the config file so the session re-reads it, then save again."
                            } else {
                                ""
                            };
                            return Err(format!(
                                "keybinding `{}` in {:?} mode, action {}: saved as {:?}, was {:?}.{}",
                                key.to_keybind_string(),
                                mode,
                                index,
                                found,
                                expected,
                                hint
                            ));
                        }
                    }
                }
            }
        }
        if self.context_menu != parsed.context_menu {
            return Err("the context menu is not what its saved form loads".to_owned());
        }
        if self.macros != parsed.macros {
            return Err("the macros are not what their saved form loads".to_owned());
        }
        Ok(())
    }
    // returns true if the config was not previouly written to disk and we successfully wrote it
    pub fn write_config_to_disk_if_it_does_not_exist(
        config: String,
        config_file_path: &Option<PathBuf>,
    ) -> bool {
        let Some(config_file_path) = config_file_path.clone() else {
            log::error!("Could not find file path to write config");
            return false;
        };
        if config_file_path.symlink_metadata().is_ok() {
            return false;
        }
        let written = Self::stage_config(&config_file_path, &config).and_then(|staged| {
            staged
                .persist_noclobber(&config_file_path)
                .map_err(|e| e.error)
        });
        match written {
            Ok(_) => true,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => false,
            Err(e) => {
                log::error!("Failed to write initial config to disk: {}", e);
                false
            },
        }
    }

    fn stage_config(path: &Path, contents: &str) -> io::Result<tempfile::NamedTempFile> {
        use std::io::Write;
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let mut staged = tempfile::NamedTempFile::new_in(parent)?;
        staged.write_all(contents.as_bytes())?;
        match std::fs::metadata(path) {
            Ok(metadata) => staged.as_file().set_permissions(metadata.permissions())?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {},
            Err(e) => return Err(e),
        }
        staged.as_file().sync_all()?;
        Ok(staged)
    }

    fn backup_current_config(
        config_file_path: &PathBuf,
    ) -> Result<Option<PathBuf>, Option<PathBuf>> {
        let current_config = match std::fs::read_to_string(config_file_path) {
            Ok(text) => text,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => {
                log::error!(
                    "Failed to read current config {}: {}",
                    config_file_path.display(),
                    e
                );
                return Err(Some(config_file_path.clone()));
            },
        };
        let mut staged = Self::stage_config(config_file_path, &current_config).map_err(|e| {
            log::error!("Failed to stage config backup: {}", e);
            Some(config_file_path.clone())
        })?;
        let config_file_name = config_file_path
            .file_name()
            .and_then(|f| f.to_str())
            .unwrap_or(DEFAULT_CONFIG_FILE_NAME);
        for i in 0..100 {
            let new_file_name = if i == 0 {
                format!("{}.bak", config_file_name)
            } else {
                format!("{}.bak.{}", config_file_name, i)
            };
            let mut potential_config_path = config_file_path.to_path_buf();
            potential_config_path.set_file_name(new_file_name);
            match staged.persist_noclobber(&potential_config_path) {
                Ok(_) => return Ok(Some(potential_config_path)),
                Err(e) if e.error.kind() == io::ErrorKind::AlreadyExists => staged = e.file,
                Err(e) => {
                    log::error!(
                        "Failed to back up config file {}: {}",
                        potential_config_path.display(),
                        e
                    );
                    return Err(Some(potential_config_path));
                },
            }
        }
        log::error!(
            "Failed to find a file name to back up the configuration to, ran out of files."
        );
        Err(None)
    }
    fn autogen_config_message(backed_up_file_name: PathBuf) -> String {
        format!("//\n// THIS FILE WAS AUTOGENERATED BY YINZ, THE PREVIOUS FILE AT THIS LOCATION WAS COPIED TO: {}\n//\n\n", backed_up_file_name.display())
    }
}

/// Main-file input for recomposing a managed save during an in-place rewrite.
/// Like the managed revision, keep the contents out of debug output.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct MainConfigRevision(std::sync::Arc<str>);

impl std::fmt::Debug for MainConfigRevision {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("MainConfigRevision")
            .finish_non_exhaustive()
    }
}

/// A canonical disk reload, classified against the watcher's previous disk view.
#[derive(Clone, Debug)]
pub struct DiskConfigChange {
    /// Start of the settled read, before opening the main file or any layer.
    pub read_started: std::time::Instant,
    pub main_revision: MainConfigRevision,
    pub config: Config,
    pub requires_live_reload: bool,
    // Present for an unchanged observation triggered by the managed drop-in.
    pub unchanged_managed_revision: Option<ManagedConfigRevision>,
}

/// Only an accepted observation advances the watcher's comparison point.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiskConfigDelivery {
    Accepted,
    Retry,
    Stop,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DiskConfigObservation {
    host_axes: [Option<u16>; 2],
    pub resolved: Config,
    pub main_revision: MainConfigRevision,
    managed_revision: Option<ManagedConfigRevision>,
}

#[derive(Default)]
struct DiskConfigHistory {
    previous: Option<DiskConfigObservation>,
    startup_axes_only: bool,
}

impl DiskConfigHistory {
    fn classify(
        &self,
        read_started: std::time::Instant,
        next: &DiskConfigObservation,
        managed_event: bool,
    ) -> DiskConfigChange {
        let unchanged = self.previous.as_ref().is_some_and(|previous| {
            previous.host_axes == next.host_axes && previous.resolved.same_settings(&next.resolved)
        });
        let startup_axes_only = self.previous.as_ref().is_some_and(|previous| {
            if previous.host_axes == next.host_axes {
                return unchanged && self.startup_axes_only;
            }
            let mut resolved = previous.resolved.clone();
            resolved.terminal.initial_columns = next.resolved.terminal.initial_columns;
            resolved.terminal.initial_rows = next.resolved.terminal.initial_rows;
            resolved.same_settings(&next.resolved)
        });
        DiskConfigChange {
            read_started,
            main_revision: next.main_revision.clone(),
            config: next.resolved.clone(),
            requires_live_reload: !startup_axes_only,
            unchanged_managed_revision: if unchanged && managed_event {
                next.managed_revision.clone()
            } else {
                None
            },
        }
    }
}

#[derive(Clone, Debug)]
pub enum ConfigWatchDirs {
    /// Without an explicit directory, discover conventional layers on each reload.
    Session {
        config_dir: Option<PathBuf>,
        search: ConfigSearch,
    },
    /// Keep the client's selection even when a directory for future drop-ins appears later.
    Named(yinz_runtime::session_checkpoint::NamedConfig),
    /// Either of these, for a session that was opened with command-line `options`. Its themes
    /// stay in use while the files select one that does not load.
    Opened {
        dirs: Box<ConfigWatchDirs>,
        options: Box<Options>,
    },
}

#[derive(PartialEq, Eq)]
struct MainConfig {
    text: String,
    modified: Option<std::time::SystemTime>,
}

// PollWatcher's content comparison opens paths separately from its file-type check.
// Keep observation and parsing of the main file tied to one checked descriptor.
fn read_main(path: &Path) -> io::Result<MainConfig> {
    let file = open_config_input(path)?;
    let modified = require_regular_file(&file)?.modified().ok();
    let text = io::read_to_string(file)?;
    Ok(MainConfig { text, modified })
}

enum ReloadError {
    Config(ConfigError),
    SelectedLayout(ConfigError),
    /// The theme directory, or the file of a selected theme. Repairing it needs no edit of a
    /// watched file.
    Themes(ConfigError),
}

impl ReloadError {
    fn retries_dependency(&self) -> bool {
        matches!(
            self,
            Self::Themes(_)
                | Self::Config(ConfigError::IoPath(..) | ConfigError::ThemeDirectory(..))
                | Self::SelectedLayout(
                    ConfigError::IoPath(..)
                        | ConfigError::KdlError(..)
                        | ConfigError::KdlDeserializationError(..)
                )
        )
    }

    fn diagnostic(&self, main_path: &Path) -> String {
        let error = match self {
            Self::Config(error) | Self::SelectedLayout(error) | Self::Themes(error) => error,
        };
        if matches!(error, ConfigError::IoPath(..)) {
            format!(
                    "Failed to reload config: {}. Restore a readable regular file at the reported path.",
                    error.diagnostic_message()
                )
        } else {
            format!(
                "Failed to reload config from {}",
                error.diagnostic_message_for_file(main_path)
            )
        }
    }
}

fn load_config_and_theme_dir(
    config_file_path: &Path,
    dirs: &ConfigWatchDirs,
    main_text: &str,
) -> Result<(DiskConfigObservation, Option<PathBuf>), ReloadError> {
    let mode = ConfigRead::Checked;
    let mut managed_revision = None;
    let config_dir = dirs.layers();
    let repository_dir = dirs.repository_dir(config_dir.as_deref());
    let (config, layout_base) = Config::read_selected_layers(
        Some(config_file_path),
        config_dir.as_deref(),
        dirs.site_dir(),
        mode,
        |_| Ok(main_text.to_owned()),
        Some(&mut managed_revision),
        false,
    )
    .map_err(ReloadError::Config)?;
    let config = config
        .resolve_repositories_in(Some(config_file_path), repository_dir)
        .map_err(ReloadError::Config)?;
    let host_axes = [
        config.terminal.initial_columns,
        config.terminal.initial_rows,
    ];
    let layout_repository_dir = if dirs.site_dir().is_some() {
        layout_base
    } else {
        repository_dir
    };
    let mut config = merge_default_layout(config, layout_base.map(Path::to_path_buf), mode)
        .map_err(ReloadError::SelectedLayout)?
        .resolve_repositories_in(Some(config_file_path), layout_repository_dir)
        .map_err(ReloadError::Config)?;
    if let Err(error) = apply_themes_with(&mut config, None, config_dir.clone(), mode) {
        let kept = dirs.opening_options().is_some_and(|options| {
            keep_opening_themes(&mut config, options, config_dir.clone(), mode).is_ok()
        });
        if !kept {
            return Err(ReloadError::Themes(error));
        }
        log::error!(
            "The selected theme was not used, and the session keeps the theme from its command \
             line: {}",
            error.diagnostic_message_for_file(config_file_path)
        );
    }
    // The directory that the files name, also while the session uses another: a repair there
    // must be seen.
    let theme_dir = config
        .options
        .theme_dir
        .clone()
        .or_else(|| home::get_theme_dir(config_dir).filter(|dir| dir.exists()));
    Ok((
        DiskConfigObservation {
            host_axes,
            resolved: config,
            main_revision: MainConfigRevision(main_text.into()),
            managed_revision,
        },
        theme_dir,
    ))
}

/// Select the themes as the session's start did, with its command-line `options` over the files.
/// Fails when the session has no theme of its own that loads.
fn keep_opening_themes(
    config: &mut Config,
    options: &Options,
    config_dir: Option<PathBuf>,
    mode: ConfigRead,
) -> Result<(), ConfigError> {
    let selected = apply_themes_with(config, Some(options.clone()), config_dir, mode)?;
    config.options.theme = selected.theme;
    config.options.theme_dark = selected.theme_dark;
    config.options.theme_light = selected.theme_light;
    config.options.explicit_theme_hue = selected.explicit_theme_hue;
    Ok(())
}

impl ConfigWatchDirs {
    /// These directories for a session that was opened with command-line `options`.
    pub fn opened_with(self, options: Option<Options>) -> Self {
        match options {
            Some(options) => Self::Opened {
                dirs: Box::new(self),
                options: Box::new(options),
            },
            None => self,
        }
    }

    fn opening_options(&self) -> Option<&Options> {
        match self {
            Self::Opened { options, .. } => Some(options),
            Self::Session { .. } | Self::Named(_) => None,
        }
    }

    /// An explicit main must be readable. An absent implicit main still allows drop-ins.
    pub fn observe(&self, main: Option<&Path>) -> Result<DiskConfigObservation, ConfigError> {
        let fallback = self.layers().map(|dir| dir.join(DEFAULT_CONFIG_FILE_NAME));
        let path = main.or(fallback.as_deref()).ok_or_else(|| {
            ConfigError::IoPath(
                io::Error::new(io::ErrorKind::NotFound, "no configuration directory"),
                DEFAULT_CONFIG_FILE_NAME.into(),
            )
        })?;
        let text = match read_main(path) {
            Ok(file) => file.text,
            Err(e) if main.is_none() && e.kind() == io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(ConfigError::IoPath(e, path.into())),
        };
        self.compose(path, &text)
    }

    fn compose(&self, path: &Path, text: &str) -> Result<DiskConfigObservation, ConfigError> {
        load_config_and_theme_dir(path, self, text)
            .map(|(view, _)| view)
            .map_err(|e| match e {
                ReloadError::Config(e)
                | ReloadError::SelectedLayout(e)
                | ReloadError::Themes(e) => e,
            })
    }

    /// A single checked read can see valid but incomplete KDL. Keep the current
    /// layers' winners and defer suspected main-file removals to the watcher.
    pub fn observe_after_save(
        &self,
        main: Option<&Path>,
        baseline: Option<&MainConfigRevision>,
        confirmed: &PluginRunners,
    ) -> Result<DiskConfigObservation, ConfigError> {
        let mut current = self.observe(main)?;
        if let (Some(path), Some(previous)) = (main, baseline)
            && previous != &current.main_revision
            && confirmed
                .keys()
                .any(|name| !current.resolved.plugin_runners.contains_key(name))
        {
            // Replaying the previous main can distinguish a removed drop-in
            // from a truncated main. Its layout may already be gone, though.
            // In that case retain only the missing names at their last known
            // values. Keep the comparison revision across intervening saves.
            let replay = self.compose(path, &previous.0);
            let fallback = match &replay {
                Ok(view) => &view.resolved.plugin_runners,
                Err(_) => confirmed,
            };
            for name in confirmed.keys() {
                if !current.resolved.plugin_runners.contains_key(name)
                    && let Some(value) = fallback.get(name)
                {
                    current
                        .resolved
                        .plugin_runners
                        .insert(name.clone(), value.clone());
                    current.main_revision.clone_from(previous);
                }
            }
        }
        Ok(current)
    }

    /// Replay an already validated save against a disk or client base. The
    /// caller must resolve overlay declarations after restoring winning aliases.
    pub fn replay_saved_settings(
        &self,
        main: Option<&Path>,
        resolved: &Config,
        fragment: &str,
    ) -> Result<Config, ConfigError> {
        let layers = self.layers();
        let layout_dir = self.layout_dir();
        let layer = Config::parse_config_layer(
            fragment,
            Some(resolved.clone()),
            ConfigRead::Checked,
            layout_dir.as_deref(),
            crate::kdl::OverlayResolution::AfterReplay,
        )?;
        layer
            .config
            .resolve_repositories_in(main, self.repository_dir(layers.as_deref()))
    }

    /// The part of `fragment` that a running session with the settings `current` can apply, if
    /// that is not all of it: a theme is left out, and logged, when its file does not load. The
    /// session then keeps the theme in use, as it does when the files select such a theme.
    pub fn without_broken_themes(&self, current: &Config, fragment: &str) -> Option<String> {
        let mut document = fragment.parse::<kdl::KdlDocument>().ok()?;
        let options = crate::kdl::options::from_kdl(&document).ok()?;
        let defined = |name: &str| {
            name == "default"
                || current.themes.get_theme(name).is_some()
                || document
                    .get("themes")
                    .and_then(|themes| themes.children())
                    .is_some_and(|themes| themes.get(name).is_some())
        };
        let mut missing: Vec<_> = [
            ("theme", options.theme),
            ("theme_dark", options.theme_dark),
            ("theme_light", options.theme_light),
        ]
        .into_iter()
        .filter_map(|(option, name)| Some((option, name?)))
        .filter(|(_, name)| !defined(name))
        .collect();
        if missing.is_empty() {
            return None;
        }
        let theme_dir = options
            .theme_dir
            .or_else(|| current.options.theme_dir.clone())
            .or_else(|| home::get_theme_dir(self.layers()))?;
        // The reload reports a directory that cannot be read.
        let (themes, skipped) = Themes::from_dir_with(theme_dir, ConfigRead::Checked).ok()?;
        missing.retain(|(option, name)| {
            let paths = skipped.iter().map(|(path, _)| path.as_path());
            let Some(index) =
                skipped_theme_file(paths, name).filter(|_| themes.get_theme(name).is_none())
            else {
                return false;
            };
            let (path, error) = &skipped[index];
            log::error!(
                "`{option} \"{name}\"` was not used, and the session keeps the theme in use: {}",
                error.diagnostic_message_for_file(path)
            );
            true
        });
        if missing.is_empty() {
            return None;
        }
        document.nodes_mut().retain(|node| {
            !missing
                .iter()
                .any(|(option, _)| *option == node.name().value())
        });
        Some(document.to_string())
    }

    pub async fn watch_seeded<F, Fut>(
        self,
        path: PathBuf,
        previous: Option<DiskConfigObservation>,
        callback: F,
    ) where
        F: Fn(DiskConfigChange) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = DiskConfigDelivery> + Send,
    {
        watch_config_file_changes_inner(
            WatchMain::Session(path),
            self,
            Some(previous),
            callback,
            || {},
            || {},
            |_| {},
        )
        .await;
    }

    /// The `layouts` folder of the session's config dir. See [`session_layout_dir`].
    pub fn layout_dir(&self) -> Option<PathBuf> {
        home::get_layout_dir(self.layers())
    }

    fn layers(&self) -> Option<PathBuf> {
        match self {
            Self::Session { config_dir, search } => {
                resolve_config_dir(config_dir.as_deref(), search)
            },
            Self::Named(choice) => choice.layer_destination().map(Path::to_path_buf),
            Self::Opened { dirs, .. } => dirs.layers(),
        }
    }

    fn site_dir(&self) -> Option<&Path> {
        match self {
            Self::Session { .. } => None,
            Self::Named(choice) => choice.site_dir(),
            Self::Opened { dirs, .. } => dirs.site_dir(),
        }
    }

    fn existing_overlay_dirs(&self) -> BTreeSet<PathBuf> {
        [self.site_dir().map(Path::to_owned), self.layers()]
            .into_iter()
            .filter_map(home::get_config_overlay_dir)
            .filter(|dir| dir.is_dir())
            .collect()
    }

    fn repository_dir<'a>(&'a self, layers: Option<&'a Path>) -> Option<&'a Path> {
        match self {
            Self::Session { .. } => layers,
            Self::Named(choice) => choice.session_layers(),
            Self::Opened { dirs, .. } => dirs.repository_dir(layers),
        }
    }
}

#[derive(Default)]
struct OverlayWatches {
    // Keep observed directories separate from successful registrations. A directory can
    // disappear between discovery and watch(), after its settings were already loaded.
    observed: BTreeSet<PathBuf>,
    registered: BTreeSet<PathBuf>,
    invalid: BTreeSet<PathBuf>,
}

impl OverlayWatches {
    fn invalidate(&mut self, paths: &[PathBuf]) -> bool {
        // An IO error can be the only evidence of a removal and rapid recreation.
        self.invalid.extend(
            self.registered
                .iter()
                .filter(|dir| !dir.is_dir() || paths.iter().any(|path| path.starts_with(dir)))
                .cloned(),
        );
        !self.invalid.is_empty()
    }

    // Return the new registrations whenever the caller must reload the layers.
    // A removal alone requires a reload even when there are no new registrations.
    fn refresh(
        &mut self,
        watcher: &mut impl notify::Watcher,
        observed: BTreeSet<PathBuf>,
    ) -> Option<BTreeSet<PathBuf>> {
        use yinz_runtime::errors::prelude::*;

        self.invalid
            .extend(self.registered.difference(&observed).cloned());
        let changed = self.observed != observed || !self.invalid.is_empty();
        for previous in std::mem::take(&mut self.invalid) {
            watcher
                .unwatch(&previous)
                .context("unwatch config drop-in directory")
                .non_fatal();
            self.registered.remove(&previous);
        }
        self.observed = observed;
        let mut added = BTreeSet::new();
        for directory in self.observed.difference(&self.registered) {
            match watcher.watch(directory, notify::RecursiveMode::NonRecursive) {
                Ok(()) => {
                    added.insert(directory.clone());
                },
                Err(error) => {
                    log::error!("Failed to watch config drop-in dir {directory:?}: {error}")
                },
            }
        }
        self.registered.extend(added.iter().cloned());
        (changed || !added.is_empty()).then_some(added)
    }
}

enum WatchMain {
    Session(PathBuf),
    Window {
        explicit: Option<PathBuf>,
        wake: Box<dyn Fn() -> bool + Send + Sync>,
    },
}

impl WatchMain {
    fn read(&self, dirs: &ConfigWatchDirs) -> io::Result<MainConfig> {
        match self {
            Self::Session(path) => read_main(path),
            Self::Window {
                explicit: Some(path),
                ..
            } => read_main(path),
            Self::Window { explicit: None, .. } => {
                if let Some(dir) = dirs.layers() {
                    match read_main(&dir.join(DEFAULT_CONFIG_FILE_NAME)) {
                        Err(error) if error.kind() == io::ErrorKind::NotFound => {},
                        result => return result,
                    }
                }
                // Native loading still applies drop-ins over defaults without a main file.
                Ok(MainConfig {
                    text: String::new(),
                    modified: None,
                })
            },
        }
    }
}

/// Drop the returned sender to stop watching when the window loop exits.
pub fn watch_window_config(
    explicit: Option<PathBuf>,
    config_dir: Option<PathBuf>,
    search: ConfigSearch,
    wake: impl Fn() -> bool + Send + Sync + 'static,
) -> io::Result<impl Drop> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()?;
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    std::thread::Builder::new()
        .name("native-config".into())
        .spawn(move || {
            runtime.block_on(async move {
                let watch = watch_config_file_changes_inner(
                    WatchMain::Window {
                        explicit,
                        wake: Box::new(wake),
                    },
                    ConfigWatchDirs::Session { config_dir, search },
                    None,
                    |_| std::future::ready(DiskConfigDelivery::Stop),
                    || {},
                    || {},
                    |_| {},
                );
                tokio::select! {
                    _ = stopped => {},
                    _ = watch => {},
                }
            });
        })?;
    Ok(stop)
}

// Tests can observe registration, main-file loss and reads through the production loop.
async fn watch_config_file_changes_inner<F, Fut>(
    source: WatchMain,
    dirs: ConfigWatchDirs,
    seed: Option<Option<DiskConfigObservation>>,
    on_config_change: F,
    on_ready: impl FnOnce() + Send,
    on_main_lost: impl Fn() + Send,
    on_main_read: impl Fn(&str) + Send,
) where
    F: Fn(DiskConfigChange) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = DiskConfigDelivery> + Send,
{
    use notify::{self, Config as WatcherConfig, Event, PollWatcher, RecursiveMode, Watcher};
    use std::time::Duration;
    use tokio::sync::mpsc;
    use tokio::time::Instant;

    const SETTLE: Duration = Duration::from_millis(100);

    fn event_is_in_theme_dir(event: &Event, theme_dir: Option<&Path>) -> bool {
        theme_dir
            .is_some_and(|theme_dir| event.paths.iter().any(|path| path.starts_with(theme_dir)))
    }

    fn log_main_read_error(source: &WatchMain, error: &io::Error) {
        match source {
            WatchMain::Session(path) => {
                log::error!("Failed to reload config from {}: {error}", path.display())
            },
            WatchMain::Window { .. } => log::error!("Failed to read native configuration: {error}"),
        }
    }

    let mut seeded = seed.is_some();
    let mut disk_history = DiskConfigHistory {
        previous: seed.flatten(),
        ..Default::default()
    };
    let mut managed_event = false;
    let mut on_ready = Some(on_ready);
    let mut last_main = None;
    let mut dependency_retry_pending = false;
    let mut last_retry_diagnostic = None;
    let mut recover_on_registration = false;
    let mut awaited_layouts = AwaitedLayouts::default();
    // Whether something else than a returned layout asked for the pending read.
    let mut other_reload = false;
    loop {
        // Wait on the main path alone when it is missing. An unusable path still
        // gets a probe and directory watches so an in-place repair is observed.
        let initial_main = loop {
            match source.read(&dirs) {
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    tokio::time::sleep(Duration::from_secs(3)).await;
                },
                result => break result,
            }
        };
        // Register the drop-in directory before reading the baseline. The session loaded its
        // configuration before this watcher started, so a drop-in created during the baseline
        // read is already in the baseline: only its discovery after registration publishes it.
        let overlay_dirs = dirs.existing_overlay_dirs();
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut watcher = match PollWatcher::new(
            move |res: Result<Event, notify::Error>| {
                let _ = tx.send(res);
            },
            // A newly discovered drop-in can be edited again in the same second.
            // PollWatcher's default mtime comparison rounds to whole seconds.
            WatcherConfig::default()
                .with_poll_interval(Duration::from_secs(1))
                .with_compare_contents(true),
        ) {
            Ok(watcher) => watcher,
            Err(error) => {
                log::error!("Failed to create config watcher: {error}");
                break;
            },
        };
        let mut overlays = OverlayWatches::default();
        let _ = overlays.refresh(&mut watcher, overlay_dirs);
        if let Ok(main) = &initial_main {
            on_main_read(&main.text);
        }
        let watched_theme_dir = initial_main.as_ref().ok().and_then(|main| {
            let WatchMain::Session(config_file_path) = &source else {
                // Reconcile the startup read after registration. Only the window loader
                // knows its CLI overrides and it does not load a session layout.
                recover_on_registration = true;
                return None;
            };
            match load_config_and_theme_dir(config_file_path, &dirs, &main.text) {
                Ok((observation, theme_dir)) => {
                    awaited_layouts = AwaitedLayouts::of(&observation.resolved, dirs.layout_dir());
                    if seeded || disk_history.previous.is_some() {
                        // Main text alone (e.g. a comment) isn't a change to the seed.
                        recover_on_registration |=
                            disk_history.previous.as_ref().is_none_or(|old| {
                                old.host_axes != observation.host_axes
                                    || !old.resolved.same_settings(&observation.resolved)
                                    || old.managed_revision != observation.managed_revision
                            });
                        seeded = false;
                    } else {
                        disk_history.previous = Some(observation);
                    }
                    theme_dir
                },
                Err(error) => {
                    // A theme directory cannot be discovered when a dependency is
                    // unusable. Retry through the same publication path.
                    if error.retries_dependency() {
                        dependency_retry_pending = true;
                        recover_on_registration = true;
                    }
                    None
                },
            }
        });
        if last_main.is_none() {
            if let Err(error) = &initial_main {
                log_main_read_error(&source, error);
            }
            last_main = Some(initial_main);
        }
        if let Some(directory) = &watched_theme_dir
            && let Err(error) = watcher.watch(directory, RecursiveMode::NonRecursive)
        {
            log::error!("Failed to watch theme dir {directory:?}, continuing without it: {error}");
        }
        if let Some(on_ready) = on_ready.take() {
            on_ready();
        }

        let mut presence_probe = tokio::time::interval(Duration::from_secs(1));
        presence_probe.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut settle_at = None;
        let main_lost = loop {
            // After a missing main returns, load the full configuration after the
            // directories are registered, so their initial snapshots cannot hide a write.
            let mut layout_returned = false;
            let reload_layers = if std::mem::take(&mut recover_on_registration) {
                true
            } else {
                tokio::select! {
                    event = rx.recv() => {
                        match event {
                            None => break false,
                            Some(Err(error)) => {
                                log::error!("Config watcher event error: {error}");
                                if overlays.invalidate(&error.paths) {
                                    continue;
                                }
                                break false;
                            },
                            Some(Ok(event)) => {
                                let overlay_event = overlays.registered.iter().any(|directory| {
                                    event.paths.iter().any(|path| {
                                        path.starts_with(directory) && path.extension().is_some_and(|extension| extension == "kdl")
                                    })
                                });
                                if !(event_is_in_theme_dir(&event, watched_theme_dir.as_deref())
                                    || overlay_event)
                                    || !(event.kind.is_remove() || event.kind.is_create() || event.kind.is_modify())
                                {
                                    continue;
                                }
                                managed_event |= home::get_config_overlay_dir(dirs.layers()).is_some_and(|directory| {
                                    event.paths.contains(&directory.join(MANAGED_CONFIG_FILE_NAME))
                                });
                                true
                            },
                        }
                    },
                    _ = presence_probe.tick() => {
                        // Register before loading so a racing write is read or observed.
                        layout_returned = awaited_layouts.can_heal();
                        if let Some(added) = overlays.refresh(&mut watcher, dirs.existing_overlay_dirs()) {
                            managed_event |= home::get_config_overlay_dir(dirs.layers())
                                .is_some_and(|dir| added.contains(&dir));
                            true
                        } else {
                            dependency_retry_pending
                        }
                    },
                    _ = tokio::time::sleep_until(settle_at.unwrap_or_else(Instant::now)),
                        if settle_at.is_some() => false,
                }
            };
            let read_started = std::time::Instant::now();
            let current = source.read(&dirs);
            if let Ok(main) = &current {
                on_main_read(&main.text);
            }
            let changed = match (last_main.as_ref(), &current) {
                (Some(Ok(previous)), Ok(main)) => previous != main,
                (Some(Err(previous)), Err(error)) => previous.kind() != error.kind(),
                _ => true,
            };
            let main = match last_main.insert(current) {
                Ok(main) => main,
                Err(error) if error.kind() == io::ErrorKind::NotFound => break true,
                Err(error) => {
                    settle_at = None;
                    if changed {
                        log_main_read_error(&source, error);
                    }
                    continue;
                },
            };
            other_reload |= changed || reload_layers;
            if changed || reload_layers || layout_returned {
                settle_at = Some(Instant::now() + SETTLE);
                continue;
            }
            if !settle_at.is_some_and(|deadline| Instant::now() >= deadline) {
                continue;
            }
            // The read after the deadline still matches the candidate.
            settle_at = None;

            let config_file_path = match &source {
                WatchMain::Window { wake, .. } => {
                    if !wake() {
                        return;
                    }
                    continue;
                },
                WatchMain::Session(path) => path,
            };
            let (config, theme_dir) =
                match load_config_and_theme_dir(config_file_path, &dirs, &main.text) {
                    Ok(loaded) => loaded,
                    Err(error) => {
                        dependency_retry_pending |= error.retries_dependency();
                        let diagnostic = error.diagnostic(config_file_path);
                        if last_retry_diagnostic.as_ref() != Some(&diagnostic) {
                            log::error!("{diagnostic}");
                            if dependency_retry_pending {
                                last_retry_diagnostic = Some(diagnostic);
                            }
                        }
                        continue;
                    },
                };
            dependency_retry_pending = false;
            last_retry_diagnostic = None;
            awaited_layouts = AwaitedLayouts::of(&config.resolved, dirs.layout_dir());
            // A reload replaces the unsaved settings of every client, so publish the return of a
            // layout only if a binding has it now.
            let unchanged = disk_history.previous.as_ref().is_some_and(|previous| {
                previous.host_axes == config.host_axes
                    && previous.resolved.same_settings(&config.resolved)
            });
            if !std::mem::take(&mut other_reload) && unchanged {
                continue;
            }
            let change = disk_history.classify(read_started, &config, managed_event);
            let startup_axes_only = !change.requires_live_reload;
            match on_config_change(change).await {
                DiskConfigDelivery::Accepted => {
                    disk_history.previous = Some(config);
                    disk_history.startup_axes_only = startup_axes_only;
                    managed_event = false;
                },
                DiskConfigDelivery::Retry => {
                    // A save overtook this read. Even an identical write may produce
                    // no filesystem event. Settle again against the accepted history.
                    other_reload = true;
                    settle_at = Some(Instant::now() + SETTLE);
                    continue;
                },
                DiskConfigDelivery::Stop => return,
            }
            if theme_dir != watched_theme_dir {
                break false;
            }
        };
        // If the directory watcher had to restart mid-settle, the next
        // registration must still publish the pending snapshot.
        recover_on_registration |= settle_at.is_some();
        other_reload = false;
        if main_lost {
            drop(watcher);
            on_main_lost();
            recover_on_registration = true;
        }
    }
}

pub async fn watch_layout_dir_changes<F, Fut>(
    layout_dir: PathBuf,
    default_layout_name: Option<String>,
    on_layout_change: F,
) where
    F: Fn(Vec<LayoutInfo>, Vec<LayoutWithError>) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = ()> + Send,
{
    use notify::{self, Config as WatcherConfig, Event, PollWatcher, RecursiveMode, Watcher};
    use std::time::Duration;
    use tokio::sync::mpsc;

    loop {
        if layout_dir.exists() {
            let (tx, mut rx) = mpsc::unbounded_channel();

            let mut watcher = match PollWatcher::new(
                move |res: Result<Event, notify::Error>| {
                    let _ = tx.send(res);
                },
                WatcherConfig::default().with_poll_interval(Duration::from_secs(1)),
            ) {
                Ok(watcher) => watcher,
                Err(_) => break,
            };

            if watcher
                .watch(&layout_dir, RecursiveMode::Recursive)
                .is_err()
            {
                break;
            }

            // Publish after registration too: a reload (or a newly created directory) may
            // already contain layouts without producing any subsequent filesystem events.
            let (layouts, layout_errors) = crate::layout::list_available_layouts(
                Some(layout_dir.clone()),
                &default_layout_name,
            );
            on_layout_change(layouts, layout_errors).await;

            while let Some(event_result) = rx.recv().await {
                match event_result {
                    Ok(event) => {
                        if event.kind.is_remove()
                            || event.kind.is_create()
                            || event.kind.is_modify()
                        {
                            tokio::time::sleep(Duration::from_millis(100)).await;

                            if !layout_dir.exists() {
                                break;
                            }

                            let (layouts, layout_errors) = crate::layout::list_available_layouts(
                                Some(layout_dir.clone()),
                                &default_layout_name,
                            );
                            on_layout_change(layouts, layout_errors).await;
                        }
                    },
                    Err(_) => break,
                }
            }
        }

        while !layout_dir.exists() {
            tokio::time::sleep(Duration::from_secs(3)).await;
        }
    }
}
pub(crate) fn configured_layout_dir(
    cli_config_options: Option<&Options>,
    config: &Config,
    config_dir: Option<PathBuf>,
) -> Option<PathBuf> {
    selected_layout_dir(cli_config_options, config, config_dir)
        // Try to get an absolute path, else let the resolution code figure this out.
        .map(|d| d.canonicalize().unwrap_or(d))
}

pub(crate) fn selected_layout_dir(
    cli_config_options: Option<&Options>,
    config: &Config,
    config_dir: Option<PathBuf>,
) -> Option<PathBuf> {
    cli_config_options
        .as_ref()
        .and_then(|cli_options| cli_options.layout_dir.clone())
        .or_else(|| config.options.layout_dir.clone())
        .or_else(|| home::get_layout_dir(config_dir))
}

/// The session's config dir: the explicit one, else the first existing conventional one.
pub(crate) fn resolve_config_dir(
    config_dir: Option<&Path>,
    search: &ConfigSearch,
) -> Option<PathBuf> {
    config_dir
        .map(Path::to_path_buf)
        .or_else(|| search.find_default_config_dir())
}

/// Where a session's configuration text finds the layouts its actions name by bare name when
/// it configures no `layout_dir`: the `layouts` folder of the explicit config dir, else of the
/// first existing conventional one. [`Config::load`] parses with this dir, so pass it to
/// [`Config::from_kdl_in`] or [`Config::from_path_in`] to parse that text again, as a
/// replacement server, a reconfigure or `setup --check` does.
pub fn session_layout_dir(config_dir: Option<&Path>, search: &ConfigSearch) -> Option<PathBuf> {
    home::get_layout_dir(resolve_config_dir(config_dir, search))
}

pub(crate) fn load_default_layout_config(
    config: Config,
    config_dir: Option<PathBuf>,
    config_path: Option<&Path>,
    mode: ConfigRead,
) -> ConfigResult {
    merge_default_layout(config, config_dir.clone(), mode)?
        .resolve_repositories_in(config_path, config_dir.as_deref())
}

fn merge_default_layout(
    config: Config,
    config_dir: Option<PathBuf>,
    mode: ConfigRead,
) -> ConfigResult {
    let layout_dir = configured_layout_dir(None, &config, config_dir);
    let layout_path = config.options.default_layout.clone();
    let (_, config) =
        crate::layout::from_path_or_default_with(layout_path.as_ref(), layout_dir, config, mode)?;
    Ok(config)
}

pub fn load_layout_and_config(
    cli_config_options: Option<&Options>,
    config: Config,
    config_dir: Option<PathBuf>,
    config_path: Option<&Path>,
    layout_string: Option<&str>,
    layout_path: Option<&std::path::Path>,
    cwd: PathBuf,
    search: &ConfigSearch,
) -> Result<(Option<yinz_types::data::LayoutInfo>, Config), ConfigError> {
    let config_dir = resolve_config_dir(config_dir.as_deref(), search);
    let layout_dir = configured_layout_dir(cli_config_options, &config, config_dir.clone());
    // Choose the layout source here; the shared layout loader resolves files and builtins.
    let (layout_info, chosen_layout) = if let Some(ref layout_string) = layout_string {
        (
            Some(yinz_types::data::LayoutInfo::Stringified(
                layout_string.to_string(),
            )),
            None,
        )
    } else if let Some(chosen_layout) = layout_path.map(std::path::Path::to_path_buf) {
        let layout_info =
            crate::layout::layout_info_from_cli(&layout_dir, &Some(chosen_layout.clone()), cwd);
        (layout_info, Some(chosen_layout))
    } else {
        let chosen_layout = cli_config_options
            .as_ref()
            .and_then(|cli_options| cli_options.default_layout.clone())
            .or_else(|| config.options.default_layout.clone());
        let layout_info = crate::layout::layout_info_from_config(&layout_dir, &chosen_layout);
        (layout_info, chosen_layout)
    };
    match layout_info {
        Some(yinz_types::data::LayoutInfo::Stringified(ref raw_layout)) => {
            crate::layout::from_stringified_layout(raw_layout, config)
                .map(|(_layout, config)| (layout_info, config))
        },
        _ => crate::layout::from_path_or_default(chosen_layout.as_ref(), layout_dir, config)
            .map(|(_layout, config)| (layout_info, config)),
    }
    .and_then(|(layout_info, config)| {
        config
            .resolve_repositories_in(config_path, config_dir.as_deref())
            .map(|config| (layout_info, config))
    })
}

/// Resolve the native handshake identity and layout configuration from the same checked read.
pub fn load_checked_layout_and_config(
    cli_config_options: Option<&Options>,
    config: Config,
    config_dir: Option<PathBuf>,
    config_path: Option<&Path>,
    layout_string: Option<&str>,
    layout_path: Option<&Path>,
    cwd: PathBuf,
    search: &ConfigSearch,
) -> Result<(Option<LayoutInfo>, Config), ConfigError> {
    let config_dir = resolve_config_dir(config_dir.as_deref(), search);
    let (identity, config) = if let Some(raw) = layout_string {
        let (_, config) =
            crate::layout::from_stringified_layout_with(raw, config, ConfigRead::Checked)?;
        (LayoutInfo::Stringified(raw.to_owned()), config)
    } else {
        let layout_dir = selected_layout_dir(cli_config_options, &config, config_dir.clone());
        let path = layout_path
            .or_else(|| cli_config_options.and_then(|options| options.default_layout.as_deref()))
            .or(config.options.default_layout.as_deref())
            .map(Path::to_path_buf);
        crate::layout::checked_native_layout(path.as_deref(), layout_dir.as_ref(), &cwd, config)?
    };
    config
        .resolve_repositories_in(config_path, config_dir.as_deref())
        .map(|config| (Some(identity), config))
}
pub fn apply_themes(
    config: &mut Config,
    cli_config_options: Option<Options>,
    config_dir: Option<PathBuf>,
    search: &ConfigSearch,
) -> Result<Options, ConfigError> {
    let config_dir = resolve_config_dir(config_dir.as_deref(), search);
    apply_themes_with(config, cli_config_options, config_dir, ConfigRead::Ordinary)
}

/// Load external themes for a checked runtime configuration.
pub fn apply_checked_themes(
    config: &mut Config,
    cli_config_options: Option<Options>,
    config_dir: Option<PathBuf>,
    search: &ConfigSearch,
) -> Result<Options, ConfigError> {
    let config_dir = resolve_config_dir(config_dir.as_deref(), search);
    apply_themes_with(config, cli_config_options, config_dir, ConfigRead::Checked)
}

/// The themes of a second view of a configuration whose load already logged the skipped files.
pub fn apply_themes_unlogged(
    config: &mut Config,
    cli_config_options: Option<Options>,
    config_dir: Option<PathBuf>,
    checked: bool,
    search: &ConfigSearch,
) -> Result<Options, ConfigError> {
    let config_dir = resolve_config_dir(config_dir.as_deref(), search);
    let mode = if checked {
        ConfigRead::Checked
    } else {
        ConfigRead::Ordinary
    };
    select_themes(config, cli_config_options, config_dir, mode)
}

/// The final theme load of a configuration: log the files that were left out, and fail when
/// `theme`, `theme_dark` or `theme_light` names a theme that one of them may define.
pub(crate) fn apply_themes_with(
    config: &mut Config,
    cli_config_options: Option<Options>,
    config_dir: Option<PathBuf>,
    mode: ConfigRead,
) -> Result<Options, ConfigError> {
    let options = select_themes(config, cli_config_options, config_dir, mode)?;
    for file in &config.skipped_themes {
        log::error!("Skipping theme file {}", file.message);
    }
    Ok(options)
}

pub(crate) fn select_themes(
    config: &mut Config,
    cli_config_options: Option<Options>,
    config_dir: Option<PathBuf>,
    mode: ConfigRead,
) -> Result<Options, ConfigError> {
    let (options, mut skipped) = merge_themes(config, cli_config_options, config_dir, mode)?;
    // The shipped colors carry the name `default` without a theme file of their own.
    let missing = [&options.theme, &options.theme_dark, &options.theme_light]
        .into_iter()
        .flatten()
        .find(|name| *name != "default" && config.themes.get_theme(name).is_none());
    // Keep the original error: callers add their remedy to a file that cannot be read.
    if let Some(name) = missing
        && let Some(index) =
            skipped_theme_file(skipped.iter().map(|(path, _)| path.as_path()), name)
    {
        return Err(skipped.swap_remove(index).1);
    }
    Ok(options)
}

/// [`apply_themes_with`] before all layers are read, or for the settings editor: a selected theme
/// that is missing is not an error, because another layer or edit can still select a good one.
pub(crate) fn preload_themes_with(
    config: &mut Config,
    cli_config_options: Option<Options>,
    config_dir: Option<PathBuf>,
    mode: ConfigRead,
) -> Result<(), ConfigError> {
    merge_themes(config, cli_config_options, config_dir, mode).map(|_| ())
}

fn merge_themes(
    config: &mut Config,
    cli_config_options: Option<Options>,
    config_dir: Option<PathBuf>,
    mode: ConfigRead,
) -> Result<(Options, Vec<(PathBuf, ConfigError)>), ConfigError> {
    let config_options = match cli_config_options {
        Some(cli_config_options) => config.options.merge(cli_config_options),
        None => config.options.clone(),
    };

    config.themes = crate::assets::get_default_themes().merge(std::mem::take(&mut config.themes));
    config.skipped_themes.clear();

    let user_theme_dir = match config_options.theme_dir.clone() {
        Some(dir) => Some(dir),
        // `config_dir` is already resolved by the caller.
        None => match home::get_theme_dir(config_dir) {
            Some(dir) if mode.exists(&dir)? => Some(dir),
            _ => None,
        },
    };
    let mut skipped = Vec::new();
    if let Some(user_theme_dir) = user_theme_dir {
        let (themes, broken) = Themes::from_dir_with(user_theme_dir, mode)?;
        config.themes.extend(themes);
        config.skipped_themes = broken
            .iter()
            .map(|(path, error)| SkippedTheme {
                path: path.clone(),
                message: error.diagnostic_message_for_file(path),
            })
            .collect();
        skipped = broken;
    }
    Ok((config_options, skipped))
}

#[cfg(test)]
fn captured_config_logs() -> &'static yinz_test_support::Watched<Vec<String>> {
    use std::sync::LazyLock;
    use yinz_test_support::Watched;

    struct ConfigLogger;
    static LOGS: LazyLock<Watched<Vec<String>>> = LazyLock::new(|| Watched::new(Vec::new()));
    static INSTALL: std::sync::Once = std::sync::Once::new();

    impl log::Log for ConfigLogger {
        fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
            metadata.level() <= log::Level::Warn && metadata.target() == module_path!()
        }

        fn log(&self, record: &log::Record<'_>) {
            if self.enabled(record.metadata()) {
                LOGS.lock().push(record.args().to_string());
            }
        }

        fn flush(&self) {}
    }

    INSTALL.call_once(|| {
        log::set_logger(&ConfigLogger).unwrap();
        log::set_max_level(log::LevelFilter::Warn);
    });
    &LOGS
}

#[cfg(test)]
#[path = "unit/config_config_test.rs"]
mod config_test;

#[cfg(test)]
#[path = "unit/config_overlay_tests.rs"]
mod overlay_tests;

#[cfg(test)]
#[path = "unit/session_layout_dir_tests.rs"]
mod session_layout_dir_tests;

#[cfg(test)]
#[path = "unit/config_kdl_discovery_tests.rs"]
mod kdl_discovery_tests;

#[cfg(test)]
#[path = "unit/config_watcher_tests.rs"]
mod watcher_tests;
