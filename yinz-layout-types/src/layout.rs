//! Shared layout and plugin launch models.
use crate::{
    command::RunCommand,
    overlay::OverlayPlacement,
    plugins::{PluginAliases, PluginTag},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fmt::{self, Display, Formatter},
    hash::{Hash, Hasher},
    path::{Path, PathBuf},
    str::FromStr,
};
use yinz_core::geometry::{PercentOrFixed, SplitDirection, SplitSize};
use yinz_core::internal_ids::TabPosition;
use yinz_core::pane_size::{Dimension, PaneGeom, MIN_TERMINAL_HEIGHT, MIN_TERMINAL_WIDTH};
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum RunPluginOrAlias {
    RunPlugin(RunPlugin),
    Alias(PluginAlias),
}

impl Default for RunPluginOrAlias {
    fn default() -> Self {
        RunPluginOrAlias::RunPlugin(Default::default())
    }
}

impl RunPluginOrAlias {
    pub fn location_string(&self) -> String {
        match self {
            RunPluginOrAlias::RunPlugin(run_plugin) => run_plugin.location.display(),
            RunPluginOrAlias::Alias(plugin_alias) => plugin_alias.name.clone(),
        }
    }
    /// Pane metadata refers to the selected manifest, even when reload follows
    /// a different declaration. Other locations keep their display spelling.
    pub fn pane_url(&self) -> String {
        if let Self::RunPlugin(plugin) = self
            && let RunPluginLocation::File(path) = &plugin.location
            && crate::plugins::plugin_entry(path) == crate::plugins::PluginEntry::Manifest
            && let Some(url) = file_url(path)
        {
            return url;
        }
        self.location_string()
    }

    pub fn location_for_serialization(&self) -> String {
        match self {
            RunPluginOrAlias::RunPlugin(plugin) => plugin.location_for_serialization(),
            RunPluginOrAlias::Alias(alias) => alias.name.clone(),
        }
    }
    pub fn populate_run_plugin_if_needed(&mut self, plugin_aliases: &PluginAliases) {
        if let RunPluginOrAlias::Alias(run_plugin_alias) = self {
            let merged_run_plugin = plugin_aliases
                .aliases
                .get(run_plugin_alias.name.as_str())
                .map(|r| {
                    let mut merged_run_plugin = r.clone().merge_configuration(
                        &run_plugin_alias
                            .configuration
                            .as_ref()
                            .map(|c| c.inner().clone()),
                    );
                    // if the alias has its own cwd, it should always override the alias
                    // value's cwd
                    if run_plugin_alias.initial_cwd.is_some() {
                        merged_run_plugin.initial_cwd = run_plugin_alias.initial_cwd.clone();
                    }
                    merged_run_plugin
                });
            run_plugin_alias.run_plugin = merged_run_plugin;
        }
    }
    pub fn get_run_plugin(&self) -> Option<RunPlugin> {
        match self {
            RunPluginOrAlias::RunPlugin(run_plugin) => Some(run_plugin.clone()),
            RunPluginOrAlias::Alias(alias) => alias.run_plugin.clone().map(|mut plugin| {
                // Layouts can prefix the launch cwd after the alias was resolved.
                // Give the persisted plugin config the same cwd as the launcher.
                if alias.initial_cwd.is_some() {
                    plugin.initial_cwd.clone_from(&alias.initial_cwd);
                }
                plugin
            }),
        }
    }
    pub fn get_configuration(&self) -> Option<PluginUserConfiguration> {
        self.get_run_plugin().map(|r| r.configuration.clone())
    }
    fn configuration_value_is_true(&self, key: &str) -> bool {
        let configuration = match self {
            RunPluginOrAlias::RunPlugin(run_plugin) => Some(&run_plugin.configuration),
            RunPluginOrAlias::Alias(alias) => alias
                .run_plugin
                .as_ref()
                .map(|run_plugin| &run_plugin.configuration)
                .or(alias.configuration.as_ref()),
        };
        configuration.is_some_and(|configuration| {
            configuration
                .inner()
                .get(key)
                .is_some_and(|value| value == "true")
        })
    }
    /// Setup instances opt into host-managed floating geometry.
    pub fn is_setup_wizard(&self) -> bool {
        self.configuration_value_is_true("is_setup_wizard")
    }

    /// The overlay placement this plugin's own configuration asks for, if any.
    ///
    /// **Compatibility shim.** Overlay-ness is a *placement*
    /// (`NewPanePlacement::Overlay`), not a property of the plugin, but it used to be spelled as
    /// `overlay`/`modal` keys in the free-form `PluginUserConfiguration` string map - which is
    /// what every keybinding, layout and third-party plugin written so far still writes. This is
    /// the one place that spelling is understood; everything downstream takes the resolved
    /// `OverlayPlacement`. It can go once the old keys are no longer in circulation.
    pub fn overlay_placement(&self) -> Option<OverlayPlacement> {
        if self.configuration_value_is_true("modal") {
            Some(OverlayPlacement::modal(None))
        } else if self.configuration_value_is_true("overlay") {
            Some(OverlayPlacement::dismissible(None))
        } else {
            None
        }
    }
    /// Whether this plugin places its own overlay, and so must not be painted at the default
    /// geometry it is born with while it gets round to it.
    ///
    /// An overlay that named no coordinates is born half the surface, *centered*
    /// (`OverlayPanes::base_geom`) - which, for a pair of panels that belong in the bottom-left
    /// corner, is squarely on top of each other. The pane is only moved out of there by its owner,
    /// a round trip later, so the launch is visible as a flash in the middle of the screen before
    /// the panel appears where it belongs. Opting in here says "do not paint me until somebody has
    /// placed me"; the first `change_overlay_coordinates` naming the pane is what releases it.
    ///
    /// The self-sizing agent dialogs and quit confirmation opt in automatically, including
    /// resolved aliases. Other plugins opt in with `awaits_placement true`; overlays that do
    /// not place themselves can still appear immediately.
    ///
    /// **The key is part of plugin identity**, as `overlay` is - a plugin is (location,
    /// configuration) - so a keybinding that writes it and a plugin-side launch that does not
    /// address two different instances.
    pub fn awaits_placement(&self) -> bool {
        self.configuration_value_is_true("awaits_placement")
            || self.get_run_plugin().is_some_and(|plugin| {
                matches!(plugin.location, RunPluginLocation::Yinz(tag)
                    if matches!(tag.to_string().as_str(), "new-agent" | "quit-confirmation"))
            })
    }
    pub fn requests_overlay(&self) -> bool {
        self.overlay_placement().is_some()
    }
    pub fn requests_modal(&self) -> bool {
        self.overlay_placement().is_some_and(|p| p.is_modal())
    }
    pub fn get_initial_cwd(&self) -> Option<PathBuf> {
        match self {
            RunPluginOrAlias::RunPlugin(plugin) => plugin.initial_cwd.clone(),
            RunPluginOrAlias::Alias(alias) => alias.initial_cwd.clone().or_else(|| {
                alias
                    .run_plugin
                    .as_ref()
                    .and_then(|plugin| plugin.initial_cwd.clone())
            }),
        }
    }

    pub fn is_equivalent_to_run(&self, run: &Option<Run>) -> bool {
        let equivalent = |requested: &RunPlugin, running: &RunPlugin| {
            requested.location == running.location
                && requested
                    .configuration
                    .same_settings(&running.configuration)
        };
        match (self, run) {
            (
                RunPluginOrAlias::Alias(self_alias),
                Some(Run::Plugin(RunPluginOrAlias::Alias(run_alias))),
            ) => {
                let empty = PluginUserConfiguration::default();
                self_alias.name == run_alias.name
                    && self_alias
                        .configuration
                        .as_ref()
                        .unwrap_or(&empty)
                        .same_settings(run_alias.configuration.as_ref().unwrap_or(&empty))
            },
            (
                RunPluginOrAlias::Alias(self_alias),
                Some(Run::Plugin(RunPluginOrAlias::RunPlugin(other_run_plugin))),
            ) => self_alias
                .run_plugin
                .as_ref()
                .is_some_and(|plugin| equivalent(plugin, other_run_plugin)),
            (
                RunPluginOrAlias::RunPlugin(self_run_plugin),
                Some(Run::Plugin(RunPluginOrAlias::RunPlugin(other_run_plugin))),
            ) => equivalent(self_run_plugin, other_run_plugin),
            _ => false,
        }
    }
    pub fn with_initial_cwd(mut self, initial_cwd: Option<PathBuf>) -> Self {
        match self {
            RunPluginOrAlias::RunPlugin(ref mut run_plugin) => {
                run_plugin.initial_cwd = initial_cwd;
            },
            RunPluginOrAlias::Alias(ref mut alias) => {
                alias.initial_cwd = initial_cwd;
            },
        }
        self
    }
    pub fn add_initial_cwd(&mut self, initial_cwd: &Path) {
        match self {
            RunPluginOrAlias::RunPlugin(run_plugin) => {
                run_plugin.initial_cwd = Some(initial_cwd.to_path_buf());
            },
            RunPluginOrAlias::Alias(alias) => {
                alias.initial_cwd = Some(initial_cwd.to_path_buf());
            },
        }
    }
    pub fn is_builtin_plugin(&self) -> bool {
        self.get_run_plugin()
            .map(|r| matches!(r.location, RunPluginLocation::Yinz(_)))
            .unwrap_or(false)
    }
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Eq)]
pub enum Run {
    #[serde(rename = "plugin")]
    Plugin(RunPluginOrAlias),
    #[serde(rename = "command")]
    Command(RunCommand),
    EditFile(PathBuf, Option<usize>, Option<PathBuf>),
    Cwd(PathBuf),
}

impl Run {
    pub fn merge(base: &Option<Run>, other: &Option<Run>) -> Option<Run> {
        // Merges a pane_template's run (`base`) with its consumer's (`other`). Every
        // pair is spelled out: a new `Run` variant has to say what it inherits, rather
        // than silently replacing the template's run the way a catch-all did.
        match (base, other) {
            (Some(Run::Command(base_run_command)), Some(Run::Command(other_run_command))) => {
                let mut merged = other_run_command.clone();
                if merged.cwd.is_none() && base_run_command.cwd.is_some() {
                    merged.cwd = base_run_command.cwd.clone();
                }
                if merged.args.is_empty() && !base_run_command.args.is_empty() {
                    merged.args = base_run_command.args.clone();
                }
                merged.target.merge_from(&base_run_command.target);
                // The parser reapplies any explicit flags on the consumer after the merge.
                // A remote login shell has no command policy to inherit.
                if merged.resume_agent.is_none() && !base_run_command.remote_default_shell {
                    merged.hold_on_start = base_run_command.hold_on_start;
                    merged.hold_on_close = base_run_command.hold_on_close;
                }
                if merged.resume_agent.is_none() && base_run_command.resume_agent.is_some() {
                    merged.resume_agent = base_run_command.resume_agent.clone();
                    merged.hold_on_start = false;
                    merged.hold_on_close = true;
                }
                // A target-only consumer runs the template's command in that target.
                if merged.command.as_os_str().is_empty()
                    && (merged.remote_default_shell || merged.target.is_bubblewrap())
                    && !base_run_command.command.as_os_str().is_empty()
                {
                    merged.command = base_run_command.command.clone();
                    merged.remote_default_shell = false;
                }
                Some(Run::Command(merged))
            },
            (Some(Run::Command(base_run_command)), Some(Run::Cwd(other_cwd))) => {
                let mut merged = base_run_command.clone();
                merged.cwd = Some(other_cwd.clone());
                Some(Run::Command(merged))
            },
            (Some(Run::Cwd(base_cwd)), Some(Run::Command(other_command))) => {
                let mut merged = other_command.clone();
                if merged.cwd.is_none() {
                    merged.cwd = Some(base_cwd.clone());
                }
                Some(Run::Command(merged))
            },
            // An explicit edit cwd has already been joined to the file by the parser.
            (Some(Run::Command(_) | Run::Cwd(_)), Some(edit @ Run::EditFile(_, _, Some(_)))) => {
                Some(edit.clone())
            },
            (Some(Run::Command(command)), Some(edit @ Run::EditFile(_, _, None))) => {
                let mut edit = edit.clone();
                if let Some(cwd) = &command.cwd {
                    edit.add_cwd(cwd);
                }
                Some(edit)
            },
            (Some(Run::Cwd(cwd)), Some(edit @ Run::EditFile(_, _, None))) => {
                let mut edit = edit.clone();
                edit.add_cwd(cwd);
                Some(edit)
            },
            (Some(Run::Plugin(base_plugin)), Some(Run::Cwd(other_cwd))) => {
                let mut merged = base_plugin.clone();
                merged.add_initial_cwd(other_cwd);
                Some(Run::Plugin(merged))
            },
            (Some(Run::Cwd(base_cwd)), Some(Run::Plugin(other_plugin))) => {
                let mut merged = other_plugin.clone();
                if merged.get_initial_cwd().is_none() {
                    merged.add_initial_cwd(base_cwd);
                }
                Some(Run::Plugin(merged))
            },
            (
                Some(Run::EditFile(file_to_edit, line_number, edit_cwd)),
                Some(Run::Cwd(other_cwd)),
            ) => {
                // The parser anchored the template's `edit` to the template's own cwd
                // (`parse_pane_command`); the consumer's cwd replaces that anchor, as it
                // replaces a command template's cwd. An `edit` written as an absolute
                // path stays where it points - unless it lies under the template's own
                // cwd, where it cannot be told from a relative one and follows the
                // consumer too.
                let file_to_edit = edit_cwd
                    .as_ref()
                    .and_then(|cwd| file_to_edit.strip_prefix(cwd).ok())
                    .unwrap_or(file_to_edit);
                Some(Run::EditFile(
                    other_cwd.join(file_to_edit),
                    *line_number,
                    Some(other_cwd.clone()),
                ))
            },
            // The consumer names a run of its own, so it replaces the template's.
            (
                Some(Run::Plugin(_) | Run::Command(_) | Run::EditFile(..)),
                Some(other @ Run::Plugin(_)),
            )
            | (Some(Run::Plugin(_) | Run::EditFile(..)), Some(other @ Run::Command(_)))
            | (Some(Run::Plugin(_) | Run::EditFile(..)), Some(other @ Run::EditFile(..)))
            | (Some(Run::Cwd(_)), Some(other @ Run::Cwd(_))) => Some(other.clone()),
            (Some(base), None) => Some(base.clone()),
            (None, Some(other)) => Some(other.clone()),
            (None, None) => None,
        }
    }
    /// Layouts store edit paths with the pane directory already joined. Both
    /// the KDL reader and the editor launcher join a relative argument again.
    pub fn edit_argument<'a>(path: &'a Path, cwd: Option<&Path>) -> &'a Path {
        if path.is_relative()
            && let Some(cwd) = cwd
            && let Ok(relative) = path.strip_prefix(cwd)
        {
            return relative;
        }
        path
    }

    /// Prefix a layout, tab or template `cwd` onto this pane's own.
    ///
    pub fn add_cwd(&mut self, cwd: &Path) {
        match self {
            Run::Command(run_command) => match run_command.cwd.as_mut() {
                Some(run_cwd) => {
                    *run_cwd = cwd.join(&run_cwd);
                },
                None => {
                    run_command.cwd = Some(cwd.to_path_buf());
                },
            },
            Run::EditFile(path_to_file, _line_number, edit_cwd) => {
                match edit_cwd.as_mut() {
                    Some(edit_cwd) => {
                        *edit_cwd = cwd.join(&edit_cwd);
                    },
                    None => {
                        let _ = edit_cwd.insert(cwd.to_path_buf());
                    },
                };
                *path_to_file = cwd.join(&path_to_file);
            },
            Run::Cwd(path) => {
                *path = cwd.join(&path);
            },
            Run::Plugin(run_plugin_or_alias) => {
                let directory = run_plugin_or_alias
                    .get_initial_cwd()
                    .map(|child| cwd.join(child));
                run_plugin_or_alias.add_initial_cwd(directory.as_deref().unwrap_or(cwd));
            },
        }
    }
    pub fn add_args(&mut self, args: Option<Vec<String>>) {
        // overrides the args of a Run::Command if they are Some
        // and not empty
        if let Some(args) = args
            && let Run::Command(run_command) = self
            && !args.is_empty()
        {
            run_command.args = args.clone();
        }
    }
    pub fn add_close_on_exit(&mut self, close_on_exit: Option<bool>) {
        // overrides the hold_on_close of a Run::Command if it is Some
        // and not empty
        if let Some(close_on_exit) = close_on_exit
            && let Run::Command(run_command) = self
        {
            run_command.hold_on_close = !close_on_exit;
        }
    }
    pub fn add_start_suspended(&mut self, start_suspended: Option<bool>) {
        // overrides the hold_on_start of a Run::Command if they are Some
        // and not empty
        if let Some(start_suspended) = start_suspended
            && let Run::Command(run_command) = self
        {
            run_command.hold_on_start = start_suspended;
        }
    }
    pub fn is_same_category(first: &Option<Run>, second: &Option<Run>) -> bool {
        matches!(
            (first, second),
            (Some(Run::Plugin(..)), Some(Run::Plugin(..)))
                | (Some(Run::Command(..)), Some(Run::Command(..)))
                | (Some(Run::EditFile(..)), Some(Run::EditFile(..)))
                | (Some(Run::Cwd(..)), Some(Run::Cwd(..)))
        )
    }
    pub fn is_terminal(run: &Option<Run>) -> bool {
        matches!(
            run,
            Some(Run::Command(..)) | Some(Run::EditFile(..)) | Some(Run::Cwd(..)) | None
        )
    }
    pub fn is_remote(&self) -> bool {
        matches!(self, Run::Command(command) if command.target.is_remote())
    }
    pub fn get_cwd(&self) -> Option<PathBuf> {
        match self {
            Run::Plugin(_) => None, // TBD
            Run::Command(run_command) => run_command.cwd.clone(),
            Run::EditFile(_file, _line_num, cwd) => cwd.clone(),
            Run::Cwd(cwd) => Some(cwd.clone()),
        }
    }
    pub fn get_run_plugin(&self) -> Option<RunPlugin> {
        match self {
            Run::Plugin(plugin) => plugin.get_run_plugin(),
            _ => None,
        }
    }
    pub fn populate_run_plugin_if_needed(&mut self, alias_dict: &PluginAliases) {
        if let Run::Plugin(run_plugin_alias) = self {
            run_plugin_alias.populate_run_plugin_if_needed(alias_dict)
        }
    }
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Serialize, Deserialize, Clone, Default)]
pub struct RunPlugin {
    #[serde(default)]
    pub _allow_exec_host_cmd: bool,
    pub location: RunPluginLocation,
    pub configuration: PluginUserConfiguration,
    pub initial_cwd: Option<PathBuf>,
    /// The path as the user wrote it, when the URL this was built from was a relative `file:`
    /// one - see `yinz_runtime::plugin_location::parse_plugin_location_with_relative`. Not part of the plugin's identity:
    /// `$cwd/keys.ts` is the same plugin however it was named.
    #[serde(default)]
    pub relative_path: Option<PathBuf>,
    /// Loading path before canonicalization, so reload follows a retargeted symlink.
    /// Canonical `location` alone determines file identity.
    #[serde(default)]
    pub declared_path: Option<PathBuf>,
}

/// The bytes `url` percent-encodes in a `file:` path segment (its `SPECIAL_PATH_SEGMENT` set).
#[cfg(unix)]
const FILE_PATH_SEGMENT: &percent_encoding::AsciiSet = &percent_encoding::CONTROLS
    .add(b' ')
    .add(b'"')
    .add(b'<')
    .add(b'>')
    .add(b'`')
    .add(b'#')
    .add(b'?')
    .add(b'{')
    .add(b'}')
    .add(b'/')
    .add(b'%')
    .add(b'\\');

/// The `file://` URL of an absolute path, spelled as `url::Url::from_file_path` spells it on Unix.
/// `None` for a relative path.
#[cfg(unix)]
fn file_url(path: &Path) -> Option<String> {
    use std::os::unix::ffi::OsStrExt;
    if !path.is_absolute() {
        return None;
    }
    let mut url = String::from("file://");
    let mut empty = true;
    for component in path.components().skip(1) {
        empty = false;
        url.push('/');
        url.extend(percent_encoding::percent_encode(
            component.as_os_str().as_bytes(),
            FILE_PATH_SEGMENT,
        ));
    }
    if empty {
        url.push('/');
    }
    Some(url)
}

/// Yinz builds only for Unix; elsewhere a file location keeps its `file:<path>` spelling.
#[cfg(not(unix))]
fn file_url(_path: &Path) -> Option<String> {
    None
}

impl RunPlugin {
    // Loading paths and launch options must not split pending reloads.
    fn collection_key(&self) -> (&RunPluginLocation, &PluginUserConfiguration) {
        (&self.location, &self.configuration)
    }

    /// Keep plugin-directory fallback when the cwd-resolved file is confirmed missing.
    pub fn location_for_serialization(&self) -> String {
        if let RunPluginLocation::File(path) = &self.location {
            let path = self.declared_path.as_ref().unwrap_or(path);
            if let Some(relative_path) = &self.relative_path
                && matches!(path.try_exists(), Ok(false))
            {
                return format!("file:{}", relative_path.display());
            }
            return file_url(path).unwrap_or_else(|| format!("file:{}", path.display()));
        }
        self.location.display()
    }

    pub fn with_configuration(mut self, configuration: BTreeMap<String, String>) -> Self {
        self.configuration = PluginUserConfiguration::new(configuration);
        self
    }
    pub fn with_initial_cwd(mut self, initial_cwd: Option<PathBuf>) -> Self {
        self.initial_cwd = initial_cwd;
        self
    }
    pub fn merge_configuration(mut self, configuration: &Option<BTreeMap<String, String>>) -> Self {
        if let Some(configuration) = configuration {
            self.configuration.merge(configuration);
        }
        self
    }
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Serialize, Deserialize, Clone, Default, Eq)]
pub struct PluginAlias {
    pub name: String,
    pub configuration: Option<PluginUserConfiguration>,
    pub initial_cwd: Option<PathBuf>,
    pub run_plugin: Option<RunPlugin>,
}

impl PartialEq for PluginAlias {
    fn eq(&self, other: &Self) -> bool {
        self.collection_key() == other.collection_key()
    }
}

impl Hash for PluginAlias {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.collection_key().hash(state);
    }
}

impl Ord for PluginAlias {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.collection_key().cmp(&other.collection_key())
    }
}

impl PartialOrd for PluginAlias {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl PluginAlias {
    // Resolving the alias and choosing a cwd must leave the key unchanged.
    fn collection_key(&self) -> (&str, &Option<PluginUserConfiguration>) {
        (&self.name, &self.configuration)
    }

    pub fn new(
        name: &str,
        configuration: &Option<BTreeMap<String, String>>,
        initial_cwd: Option<PathBuf>,
    ) -> Self {
        PluginAlias {
            name: name.to_owned(),
            configuration: configuration
                .as_ref()
                .map(|c| PluginUserConfiguration::new(c.clone())),
            initial_cwd,
            ..Default::default()
        }
    }
    pub fn set_caller_cwd_if_not_set(&mut self, caller_cwd: Option<PathBuf>) {
        // we do this only for an alias because in all other cases this will be handled by the
        // "cwd" configuration key above
        // for an alias we might have cases where the cwd is defined on the alias but we still
        // want to pass the "caller" cwd for the plugin the alias resolves into (eg. a
        // filepicker that has access to the whole filesystem but wants to start in a specific
        // folder)
        if let Some(caller_cwd) = caller_cwd
            && self
                .configuration
                .as_ref()
                .map(|c| c.inner().get("caller_cwd").is_none())
                .unwrap_or(true)
        {
            let configuration = self
                .configuration
                .get_or_insert_with(|| PluginUserConfiguration::new(BTreeMap::new()));
            configuration.insert("caller_cwd", caller_cwd.display().to_string());
        }
    }
    pub fn set_caller_terminal_pane_id_if_not_set(
        &mut self,
        pane_id: Option<yinz_core::internal_ids::TerminalId>,
    ) {
        if let Some(pane_id) = pane_id {
            let configuration = self
                .configuration
                .get_or_insert_with(|| PluginUserConfiguration::new(BTreeMap::new()));
            if configuration
                .inner()
                .get("caller_terminal_pane_id")
                .is_none()
            {
                configuration.insert("caller_terminal_pane_id", pane_id.to_string());
            }
        }
    }
}

impl PartialEq for RunPlugin {
    fn eq(&self, other: &Self) -> bool {
        self.collection_key() == other.collection_key()
    }
}
impl Eq for RunPlugin {}

impl Hash for RunPlugin {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.collection_key().hash(state);
    }
}

impl Ord for RunPlugin {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.collection_key().cmp(&other.collection_key())
    }
}

impl PartialOrd for RunPlugin {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Default, Clone, Serialize, Deserialize, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PluginUserConfiguration(BTreeMap<String, String>);

impl PluginUserConfiguration {
    pub fn new(mut configuration: BTreeMap<String, String>) -> Self {
        // reserved words
        configuration.remove("hold_on_close");
        configuration.remove("hold_on_start");
        configuration.remove("cwd");
        configuration.remove("name");
        configuration.remove("direction");
        configuration.remove("floating");
        configuration.remove("move_to_focused_tab");
        configuration.remove("launch_new");
        configuration.remove("payload");
        configuration.remove("skip_cache");
        configuration.remove("title");
        configuration.remove("in_place");
        configuration.remove("skip_plugin_cache");

        PluginUserConfiguration(configuration)
    }
    pub fn inner(&self) -> &BTreeMap<String, String> {
        &self.0
    }
    pub fn into_inner(self) -> BTreeMap<String, String> {
        self.0
    }
    // Only these keys are stamped by the launcher. Preserve all user settings,
    // including any other key beginning with "caller_".
    fn settings(&self) -> impl Iterator<Item = (&String, &String)> {
        self.0.iter().filter(|(key, _)| {
            !matches!(
                key.as_str(),
                "caller_cwd" | "caller_terminal_pane_id" | "caller_terminal_pane_ref"
            )
        })
    }

    /// Compare the configuration that identifies a running instance. Two
    /// callers of the same plugin may have different folders and pane refs.
    /// Storage and wire equality still include all of the original fields.
    pub fn same_settings(&self, other: &Self) -> bool {
        self.settings().eq(other.settings())
    }

    pub fn has_settings(&self) -> bool {
        self.settings().next().is_some()
    }

    /// Snapshot the settings for an owned identity key or a status report.
    pub fn without_caller_context(&self) -> BTreeMap<String, String> {
        self.settings()
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect()
    }
    pub fn insert(&mut self, config_key: impl Into<String>, config_value: impl Into<String>) {
        self.0.insert(config_key.into(), config_value.into());
    }
    pub fn merge(&mut self, other_config: &BTreeMap<String, String>) {
        for (key, value) in other_config {
            self.0.insert(key.to_owned(), value.clone());
        }
    }
}

impl FromStr for PluginUserConfiguration {
    type Err = &'static str;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let mut ret = BTreeMap::new();
        let configs = s.split(',');
        for config in configs {
            let mut config = config.split('=');
            let key = config.next().ok_or("invalid configuration key")?.to_owned();
            let value = config.map(|c| c.to_owned()).collect::<Vec<_>>().join("=");
            ret.insert(key, value);
        }
        Ok(PluginUserConfiguration(ret))
    }
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum RunPluginLocation {
    File(PathBuf),
    Yinz(PluginTag),
    Git(crate::git_plugin::GitPlugin),
}

impl Default for RunPluginLocation {
    fn default() -> Self {
        RunPluginLocation::File(Default::default())
    }
}

impl RunPluginLocation {
    pub fn display(&self) -> String {
        match self {
            RunPluginLocation::File(pathbuf) => format!("file:{}", pathbuf.display()),
            RunPluginLocation::Yinz(plugin_tag) => format!("yinz:{}", plugin_tag),
            RunPluginLocation::Git(plugin) => plugin.descriptor(),
        }
    }
}

impl fmt::Display for RunPluginLocation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> Result<(), fmt::Error> {
        match self {
            Self::File(path) => match path.to_str() {
                Some(path) => f.write_str(path),
                None => f.write_str(&crate::plugins::native_key("yinz-native-file", path)),
            },
            Self::Yinz(tag) => write!(f, "{}", tag),
            Self::Git(plugin) => write!(f, "{}", plugin.descriptor()),
        }
    }
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, PartialEq, Eq, Hash, Ord, PartialOrd, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", schemars(transform = swap_keys))]
pub enum LayoutConstraint {
    MaxPanes(usize),
    MinPanes(usize),
    ExactPanes(usize),
    NoConstraint,
}

// Swap maps use serde_json object keys. Only the unit variant can be a key.
#[cfg(feature = "schema")]
fn swap_keys(schema: &mut schemars::Schema) {
    *schema = schemars::json_schema!({"type": "string", "enum": [LayoutConstraint::NoConstraint]});
}

impl Display for LayoutConstraint {
    fn fmt(&self, f: &mut Formatter) -> std::fmt::Result {
        match self {
            LayoutConstraint::MaxPanes(max_panes) => write!(f, "max_panes={}", max_panes),
            LayoutConstraint::MinPanes(min_panes) => write!(f, "min_panes={}", min_panes),
            LayoutConstraint::ExactPanes(exact_panes) => write!(f, "exact_panes={}", exact_panes),
            LayoutConstraint::NoConstraint => write!(f, ""),
        }
    }
}

pub type SwapTiledLayout = (BTreeMap<LayoutConstraint, TiledPaneLayout>, Option<String>); // Option<String> is the swap layout name
pub type SwapFloatingLayout = (
    BTreeMap<LayoutConstraint, Vec<FloatingPaneLayout>>,
    Option<String>,
); // Option<String> is the swap layout name

#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Eq, Default)]
pub struct Layout {
    pub tabs: Vec<(Option<String>, TiledPaneLayout, Vec<FloatingPaneLayout>)>,
    pub focused_tab_index: Option<TabPosition>,
    pub template: Option<(TiledPaneLayout, Vec<FloatingPaneLayout>)>,
    pub swap_layouts: Vec<(TiledPaneLayout, Vec<FloatingPaneLayout>)>,
    pub swap_tiled_layouts: Vec<SwapTiledLayout>,
    pub swap_floating_layouts: Vec<SwapFloatingLayout>,
}

/// Layout configuration for a single tab in multi-tab override
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct TabLayoutInfo {
    /// Zero-based display position, resolved to a stable ID by the screen.
    pub tab_index: TabPosition,
    pub tab_name: Option<String>,
    pub tiled_layout: TiledPaneLayout,
    pub floating_layouts: Vec<FloatingPaneLayout>,
    pub swap_tiled_layouts: Option<Vec<SwapTiledLayout>>,
    pub swap_floating_layouts: Option<Vec<SwapFloatingLayout>>,
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Eq, Default)]
pub struct FloatingPaneLayout {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(required))]
    pub pane_tabs: Option<crate::pane_tabs::PaneTabsLayout>,
    pub name: Option<String>,
    pub height: Option<PercentOrFixed>,
    pub width: Option<PercentOrFixed>,
    pub x: Option<PercentOrFixed>,
    pub y: Option<PercentOrFixed>,
    pub pinned: Option<bool>,
    pub borderless: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(required))]
    pub exclude_from_sync: Option<bool>,
    pub run: Option<Run>,
    pub focus: Option<bool>,
    pub already_running: bool,
    pub pane_initial_contents: Option<String>,
    pub logical_position: Option<usize>,
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    #[cfg_attr(feature = "schema", schemars(extend("minProperties" = 1)))]
    pub metadata: yinz_core::pane_metadata::PaneMetadataMap,
    pub default_fg: Option<String>,
    pub default_bg: Option<String>,
}

/// Bytes stored by a layout slot after the active descriptor is merged into its pane.
pub fn layout_slot_metadata_bytes(
    map: &yinz_core::pane_metadata::PaneMetadataMap,
    tabs: Option<&crate::pane_tabs::PaneTabsLayout>,
) -> Result<usize, &'static str> {
    use yinz_core::pane_metadata::pane_metadata_bytes;
    match tabs {
        Some(tabs) => pane_tab_mount_metadata_bytes(map, tabs, tabs.active),
        None => pane_metadata_bytes(map),
    }
}

pub fn pane_tab_mount_metadata_bytes(
    map: &yinz_core::pane_metadata::PaneMetadataMap,
    tabs: &crate::pane_tabs::PaneTabsLayout,
    existing: usize,
) -> Result<usize, &'static str> {
    use yinz_core::pane_metadata::pane_metadata_bytes;
    let mut active_bytes = pane_metadata_bytes(map)?;
    let mut dormant_bytes = 0;
    for (index, descriptor) in tabs.tabs.iter().enumerate() {
        let bytes = pane_metadata_bytes(&descriptor.metadata)?;
        if index != existing {
            dormant_bytes += bytes;
        } else if map.is_empty() {
            active_bytes = bytes;
        } else if bytes > 0 {
            let mut merged = map.clone();
            merged.extend(descriptor.metadata.clone());
            active_bytes = pane_metadata_bytes(&merged)?;
        }
    }
    Ok(active_bytes + dormant_bytes)
}

/// Validate every annotation in a tab import, including deferred pane-tab slots.
pub fn layout_metadata_bytes(
    tiled: &TiledPaneLayout,
    floating: &[FloatingPaneLayout],
) -> Result<usize, &'static str> {
    fn tree(node: &TiledPaneLayout) -> Result<usize, &'static str> {
        let mut bytes = layout_slot_metadata_bytes(&node.metadata, node.pane_tabs.as_ref())?;
        for child in &node.children {
            bytes += tree(child)?;
        }
        Ok(bytes)
    }
    let mut bytes = tree(tiled)?;
    for pane in floating {
        bytes += layout_slot_metadata_bytes(&pane.metadata, pane.pane_tabs.as_ref())?;
    }
    Ok(bytes)
}

impl FloatingPaneLayout {
    pub fn populate_plugin_aliases(&mut self, aliases: &PluginAliases) {
        if let Some(run) = &mut self.run {
            run.populate_run_plugin_if_needed(aliases);
        }
        if let Some(tabs) = &mut self.pane_tabs {
            for descriptor in &mut tabs.tabs {
                descriptor.populate_plugin_alias(aliases);
            }
        }
    }

    pub fn new() -> Self {
        FloatingPaneLayout {
            pane_tabs: None,
            name: None,
            height: None,
            width: None,
            x: None,
            y: None,
            pinned: None,
            borderless: None,
            exclude_from_sync: None,
            run: None,
            focus: None,
            already_running: false,
            pane_initial_contents: None,
            logical_position: None,
            metadata: Default::default(),
            default_fg: None,
            default_bg: None,
        }
    }
    pub fn add_cwd_to_layout(&mut self, cwd: &Path) {
        add_pane_cwd(&mut self.run, &mut self.pane_tabs, cwd);
    }

    /// A caller's local directory never names a directory on an SSH host.
    pub fn add_local_cwd(&mut self, cwd: &Path) {
        if !self.run.as_ref().is_some_and(Run::is_remote) {
            self.add_cwd_to_layout(cwd);
        }
    }

    pub fn add_start_suspended(&mut self, start_suspended: Option<bool>) {
        if let Some(run) = self.run.as_mut() {
            run.add_start_suspended(start_suspended);
        }
    }
}

fn add_pane_cwd(
    run: &mut Option<Run>,
    pane_tabs: &mut Option<crate::pane_tabs::PaneTabsLayout>,
    cwd: &Path,
) {
    if let Some(tabs) = pane_tabs.as_mut() {
        for tab in &mut tabs.tabs {
            tab.add_cwd(cwd);
        }
    }
    match run.as_mut() {
        Some(run) => run.add_cwd(cwd),
        None => {
            *run = Some(Run::Cwd(cwd.to_path_buf()));
        },
    }
    if let (Some(tabs), Some(Run::Plugin(plugin))) = (pane_tabs.as_ref(), run.as_mut())
        && let Some(selected) = tabs.tabs.get(tabs.active)
    {
        *plugin = plugin
            .clone()
            .with_initial_cwd(selected.initial_cwd.clone());
    }
}

impl From<&TiledPaneLayout> for FloatingPaneLayout {
    fn from(pane_layout: &TiledPaneLayout) -> Self {
        FloatingPaneLayout {
            pane_tabs: pane_layout.pane_tabs.clone(),
            exclude_from_sync: pane_layout.exclude_from_sync,
            metadata: pane_layout.metadata.clone(),
            name: pane_layout.name.clone(),
            run: pane_layout.run.clone(),
            focus: pane_layout.focus,
            ..Default::default()
        }
    }
}

/// The name of the split whose `children` node stands for an area that the bars of a saved or moved
/// tab left free, see [`TiledPaneLayout::has_only_bars`]. Only the code that saves and moves tabs
/// gives a split this name.
///
/// Older versions read the name of a split and do nothing with it. They put the bars next to each
/// other. A property that they do not know would make them refuse the whole session.
pub const FREE_AREA_NAME: &str = "yinz:free-area";

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Eq, Default)]
pub struct TiledPaneLayout {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(required))]
    pub pane_tabs: Option<crate::pane_tabs::PaneTabsLayout>,
    pub children_split_direction: SplitDirection,
    pub name: Option<String>,
    pub children: Vec<TiledPaneLayout>,
    // Along the parent's `children_split_direction`. A percentage is a share of what the parent's
    // fixed-size children leave of the parent, not of the tab. Without a size, a pane shares
    // equally with the others what the percentages leave.
    pub split_size: Option<SplitSize>,
    pub run: Option<Run>,
    pub borderless: Option<bool>,
    pub focus: Option<bool>,
    // Where the panes that replace the `children` node are inserted: how many of `children`
    // precede it. The node itself is not in `children`. A layout sent by an older client can
    // carry a larger number, which means after the last pane.
    pub external_children_index: Option<usize>,
    pub children_are_stacked: bool,
    pub is_expanded_in_stack: bool,
    pub exclude_from_sync: Option<bool>,
    pub run_instructions_to_ignore: Vec<Option<Run>>,
    pub hide_floating_panes: bool, // only relevant if this is the base layout
    /// Whether the user chose the name of the tab this is the base layout of, rather than the
    /// layout giving it one. Only a chosen name holds off the project the tab would otherwise
    /// show. Set by a name typed in a command, and by a resurrected session for a rename.
    #[serde(default)]
    pub user_named: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(required))]
    pub tab_group: Option<yinz_core::tab_bar::TabGroupInfo>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    #[cfg_attr(feature = "schema", schemars(extend("const" = true)))]
    pub group_focused: bool,
    pub pane_initial_contents: Option<String>,
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    #[cfg_attr(feature = "schema", schemars(extend("minProperties" = 1)))]
    pub metadata: yinz_core::pane_metadata::PaneMetadataMap,
    pub default_fg: Option<String>,
    pub default_bg: Option<String>,
}

impl TiledPaneLayout {
    /// Leaf slots in the same first-child-first order as extract_run_instructions.
    /// Warp layouts contain no ignored runs.
    pub fn warp_slots_mut(&mut self) -> Vec<&mut Self> {
        if self.children.is_empty() {
            return vec![self];
        }
        let mut first = Vec::new();
        let mut rest = Vec::new();
        for child in &mut self.children {
            let mut slots = child.warp_slots_mut().into_iter();
            first.extend(slots.next());
            rest.extend(slots);
        }
        first.extend(rest);
        first
    }

    pub fn insert_children_layout(&mut self, children_layout: &mut TiledPaneLayout) -> bool {
        // returns true if successfully inserted and false otherwise
        match self.external_children_index {
            Some(external_children_index) => {
                let index = external_children_index.min(self.children.len());
                self.children.insert(index, children_layout.clone());
                self.external_children_index = None;
                true
            },
            None => {
                for pane in self.children.iter_mut() {
                    if pane.insert_children_layout(children_layout) {
                        return true;
                    }
                }
                false
            },
        }
    }
    pub fn insert_children_nodes(&mut self, children_nodes: &mut Vec<TiledPaneLayout>) -> bool {
        // returns true if successfully inserted and false otherwise
        match self.external_children_index {
            Some(external_children_index) => {
                let index = external_children_index.min(self.children.len());
                self.children.splice(index..index, children_nodes.drain(..));
                self.external_children_index = None;
                true
            },
            None => {
                for pane in self.children.iter_mut() {
                    if pane.insert_children_nodes(children_nodes) {
                        return true;
                    }
                }
                false
            },
        }
    }
    pub fn children_block_count(&self) -> usize {
        let mut count = 0;
        if self.external_children_index.is_some() {
            count += 1;
        }
        for pane in &self.children {
            count += pane.children_block_count();
        }
        count
    }
    pub fn pane_count(&self) -> usize {
        if self.children.is_empty() {
            1 // self
        } else {
            let mut pane_count = 0;
            for child in &self.children {
                pane_count += child.pane_count();
            }
            pane_count
        }
    }
    /// Whether this is how a tab that has only its bars and floating panes was saved or moved:
    /// plugin panes of a given size around a [marked](FREE_AREA_NAME) `children` node.
    /// [`Self::position_panes_in_space`] then leaves the area of the node free.
    ///
    /// The mark decides, not the shape. A template with a sidebar plugin beside its `children` node
    /// has the same shape in a tab without panes, but there the sidebar is the content.
    pub fn has_only_bars(&self) -> bool {
        self.contains_free_area()
            && self
                .extract_run_instructions()
                .iter()
                .all(|run| matches!(run, Some(Run::Plugin(_))))
    }
    /// Which place among the panes of [`Self::position_panes_in_space`] the pane gets that takes the
    /// free area. `None` unless the layout [has only bars](Self::has_only_bars).
    pub fn place_of_free_area(&self) -> Option<usize> {
        if !self.has_only_bars() {
            return None;
        }
        let mut filled = self.clone();
        filled.insert_children_layout(&mut TiledPaneLayout::default());
        filled
            .extract_run_instructions()
            .iter()
            .position(Option::is_none)
    }
    /// Take the [mark](FREE_AREA_NAME) off a layout whose panes have been placed. Laid out again for
    /// another number of panes, its split can become a pane, which would show the mark as its title.
    pub fn remove_free_area_mark(&mut self) {
        if self.name.as_deref() == Some(FREE_AREA_NAME) {
            self.name = None;
        }
        self.children
            .iter_mut()
            .for_each(Self::remove_free_area_mark);
    }
    fn contains_free_area(&self) -> bool {
        self.free_area_index().is_some() || self.children.iter().any(Self::contains_free_area)
    }
    /// How many of `children` precede the area that they leave to the marked `children` node.
    fn free_area_index(&self) -> Option<usize> {
        let index = self.external_children_index?;
        let leaves_an_area = self.name.as_deref() == Some(FREE_AREA_NAME)
            && !self.children.is_empty()
            && !self.children_are_stacked
            && self.children.iter().all(|pane| pane.split_size.is_some());
        leaves_an_area.then(|| index.min(self.children.len()))
    }
    fn children_node_replaces_pane(&self) -> Option<bool> {
        if self.external_children_index.is_some() {
            Some(self.children.is_empty())
        } else {
            self.children
                .iter()
                .find_map(Self::children_node_replaces_pane)
        }
    }
    pub fn position_panes_in_space(
        &self,
        space: &PaneGeom,
        max_panes: Option<usize>,
        ignore_percent_split_sizes: bool,
        focus_layout_if_not_focused: bool,
    ) -> Result<Vec<(TiledPaneLayout, PaneGeom)>, LayoutError> {
        let layouts = match max_panes {
            Some(max_panes) => {
                let mut layout_to_split = self.clone();
                let pane_count_in_layout = layout_to_split.pane_count();
                if max_panes > pane_count_in_layout {
                    // A childless placeholder was counted as a pane and becomes a container.
                    // With siblings, its parent was already a container and needs no replacement.
                    let children_count = (max_panes - pane_count_in_layout)
                        + usize::from(
                            layout_to_split
                                .children_node_replaces_pane()
                                .unwrap_or(false),
                        );
                    let mut extra_children = vec![TiledPaneLayout::default(); children_count];
                    if !layout_to_split.has_focused_node()
                        && focus_layout_if_not_focused
                        && let Some(last_child) = extra_children.last_mut()
                    {
                        last_child.focus = Some(true);
                    }
                    let _ = layout_to_split.insert_children_nodes(&mut extra_children);
                } else {
                    layout_to_split.truncate(max_panes);
                }
                if !layout_to_split.has_focused_node() && focus_layout_if_not_focused {
                    layout_to_split.focus_deepest_pane();
                }

                let mut stack_id = 0;
                split_space(
                    space,
                    &layout_to_split,
                    ignore_percent_split_sizes,
                    false,
                    &mut stack_id,
                )?
            },
            None => {
                let mut stack_id = 0;
                split_space(
                    space,
                    self,
                    ignore_percent_split_sizes,
                    self.has_only_bars(),
                    &mut stack_id,
                )?
            },
        };
        for (_pane_layout, pane_geom) in layouts.iter() {
            if !pane_geom.is_at_least_minimum_size()
                || (pane_geom.rows.is_percent() && pane_geom.rows.as_usize() < MIN_TERMINAL_HEIGHT)
                || (pane_geom.cols.is_percent() && pane_geom.cols.as_usize() < MIN_TERMINAL_WIDTH)
            {
                return Err(LayoutError::UndersizedPane);
            }
        }
        Ok(layouts)
    }
    pub fn extract_run_instructions(&self) -> Vec<Option<Run>> {
        // the order of these run instructions is significant and needs to be the same
        // as the order of the "flattened" layout panes received from eg. position_panes_in_space
        let mut run_instructions = vec![];
        if self.children.is_empty() {
            run_instructions.push(self.run.clone());
        }
        let mut run_instructions_of_children = vec![];
        for child in &self.children {
            let mut child_run_instructions = child.extract_run_instructions();
            // add the only first child to run_instructions only adding the others after all the
            // childfree panes have been added so that the returned vec will be sorted breadth-first
            if !child_run_instructions.is_empty() {
                run_instructions.push(child_run_instructions.remove(0));
            }
            run_instructions_of_children.append(&mut child_run_instructions);
        }
        run_instructions.append(&mut run_instructions_of_children);
        self.take_running_pane_slots(&mut run_instructions, |run| run);
        run_instructions
    }

    /// Remove the slots reserved for running panes, in the order of the
    /// ignored instructions. Spawning and positioning must skip the same
    /// slots, even when several panes have the same command.
    pub fn take_running_pane_slots<T>(
        &self,
        slots: &mut Vec<T>,
        run: impl Fn(&T) -> &Option<Run>,
    ) -> Vec<Option<T>> {
        // Claim all exact matches before any fallback can take a later
        // pane's slot. A bare cwd is an open slot with a working directory.
        let mut reserved: Vec<_> = self
            .run_instructions_to_ignore
            .iter()
            .map(|wanted| {
                slots
                    .iter()
                    .position(|slot| run(slot) == wanted)
                    .map(|i| slots.remove(i))
            })
            .collect();
        for slot in &mut reserved {
            if slot.is_none()
                && let Some(i) = slots
                    .iter()
                    .position(|s| matches!(run(s), None | Some(Run::Cwd(_))))
            {
                *slot = Some(slots.remove(i));
            }
        }
        reserved
    }

    fn next_empty_slot(&mut self) -> Option<&mut Self> {
        let vacant =
            |pane: &Self| pane.children.is_empty() && matches!(pane.run, None | Some(Run::Cwd(_)));
        if self.children.is_empty() {
            return vacant(self).then_some(self);
        }
        // Prefer a direct child to a nested slot. Spawn order can differ
        // (see filled_terminal_index).
        if let Some(index) = self.children.iter().position(vacant) {
            return self.children.get_mut(index);
        }
        self.children.iter_mut().find_map(Self::next_empty_slot)
    }

    /// Return the actual invocation so aliases can be resolved with the slot's directory.
    pub fn insert_in_empty_slot(&mut self, run: Run) -> Option<&mut Run> {
        let slot = self.next_empty_slot()?;
        // A vacant slot's directory is local. An omitted SSH cwd selects the remote home.
        slot.run = if run.is_remote() {
            Some(run)
        } else {
            Run::merge(&slot.run, &Some(run))
        };
        slot.run.as_mut()
    }

    pub fn replace_next_empty_slot_with_run(&mut self, run: Run) -> bool {
        self.insert_in_empty_slot(run).is_some()
    }
    pub fn ignore_run_instruction(&mut self, run_instruction: Option<Run>) {
        self.run_instructions_to_ignore.push(run_instruction);
    }
    pub fn with_one_pane() -> Self {
        TiledPaneLayout {
            children: vec![TiledPaneLayout::default()],
            ..Default::default()
        }
    }
    pub fn add_cwd_to_layout(&mut self, cwd: &Path) {
        add_pane_cwd(&mut self.run, &mut self.pane_tabs, cwd);
        for child in &mut self.children {
            child.add_cwd_to_layout(cwd);
        }
    }

    /// Apply a local caller's cwd to the local parts of a mixed layout.
    pub fn add_local_cwd(&mut self, cwd: &Path) {
        if !self.run.as_ref().is_some_and(Run::is_remote) {
            add_pane_cwd(&mut self.run, &mut self.pane_tabs, cwd);
        }
        for child in &mut self.children {
            child.add_local_cwd(cwd);
        }
    }
    pub fn populate_plugin_aliases_in_layout(&mut self, plugin_aliases: &PluginAliases) {
        if let Some(tabs) = &mut self.pane_tabs {
            for descriptor in &mut tabs.tabs {
                descriptor.populate_plugin_alias(plugin_aliases);
            }
        }
        if let Some(run) = self.run.as_mut() {
            run.populate_run_plugin_if_needed(plugin_aliases)
        }
        for child in self.children.iter_mut() {
            child.populate_plugin_aliases_in_layout(plugin_aliases);
        }
    }
    pub fn deepest_depth(&self) -> usize {
        let mut deepest_child_depth = 0;
        for child in self.children.iter() {
            let child_deepest_depth = child.deepest_depth();
            if child_deepest_depth > deepest_child_depth {
                deepest_child_depth = child_deepest_depth;
            }
        }
        deepest_child_depth + 1
    }
    pub fn focus_deepest_pane(&mut self) {
        let mut deepest_child_index = None;
        let mut deepest_path = 0;
        for (i, child) in self.children.iter().enumerate() {
            let child_deepest_path = child.deepest_depth();
            if child_deepest_path >= deepest_path {
                deepest_path = child_deepest_path;
                deepest_child_index = Some(i)
            }
        }
        match deepest_child_index {
            Some(deepest_child_index) => {
                if let Some(child) = self.children.get_mut(deepest_child_index) {
                    child.focus_deepest_pane();
                }
            },
            None => {
                self.focus = Some(true);
            },
        }
    }
    /// Keep the first slots in run order, returning the number of retained leaves.
    /// A layout with no children still represents one pane.
    pub fn truncate(&mut self, max_panes: usize) -> usize {
        if self.children.is_empty() {
            return 1;
        }
        if max_panes <= 1 {
            // Collapse the container into its first real pane. Its outer size belongs
            // to the parent split, while the leaf's own size was internal to this split.
            let size = self.split_size;
            while !self.children.is_empty() {
                *self = self.children.remove(0);
            }
            self.split_size = size;
            return 1;
        }
        self.children.truncate(max_panes);
        // Every sibling contributes its first slot before any contributes a second.
        let mut extra = max_panes - self.children.len();
        for child in &mut self.children {
            extra -= child.truncate(1 + extra) - 1;
        }
        max_panes - extra
    }
    pub fn has_focused_node(&self) -> bool {
        if self.focus.unwrap_or(false) {
            return true;
        };
        for child in &self.children {
            if child.has_focused_node() {
                return true;
            }
        }
        false
    }
    pub fn recursively_add_start_suspended(&mut self, start_suspended: Option<bool>) {
        if let Some(run) = self.run.as_mut() {
            run.add_start_suspended(start_suspended);
        }
        for child in self.children.iter_mut() {
            child.recursively_add_start_suspended(start_suspended);
        }
    }
}

#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Eq)]
pub enum LayoutParts {
    Tabs(Vec<(Option<String>, Layout)>), // String is the tab name
    Panes(Vec<Layout>),
}

impl LayoutParts {
    pub fn is_empty(&self) -> bool {
        match self {
            LayoutParts::Panes(panes) => panes.is_empty(),
            LayoutParts::Tabs(tabs) => tabs.is_empty(),
        }
    }
    pub fn insert_pane(&mut self, index: usize, layout: Layout) -> Result<(), &'static str> {
        match self {
            LayoutParts::Panes(panes) => {
                panes.insert(index, layout);
                Ok(())
            },
            LayoutParts::Tabs(_tabs) => Err("Trying to insert a pane into a tab layout"),
        }
    }
}

impl Default for LayoutParts {
    fn default() -> Self {
        LayoutParts::Panes(vec![])
    }
}

impl Layout {
    pub fn new_tab(&self) -> (TiledPaneLayout, Vec<FloatingPaneLayout>) {
        self.template.clone().unwrap_or_default()
    }

    /// Resolve a local caller's directory after parsing, so an explicit layout
    /// root still wins and SSH commands keep their remote paths.
    pub fn add_local_cwd(&mut self, cwd: &Path) {
        let tabs = self
            .tabs
            .iter_mut()
            .map(|(_, tiled, floats)| (tiled, floats));
        let template = self
            .template
            .iter_mut()
            .map(|(tiled, floats)| (tiled, floats));
        for (tiled, floats) in tabs.chain(template) {
            tiled.add_local_cwd(cwd);
            for pane in floats {
                pane.add_local_cwd(cwd);
            }
        }
        for (layouts, _) in &mut self.swap_tiled_layouts {
            for tiled in layouts.values_mut() {
                tiled.add_local_cwd(cwd);
            }
        }
        for (layouts, _) in &mut self.swap_floating_layouts {
            for pane in layouts.values_mut().flatten() {
                pane.add_local_cwd(cwd);
            }
        }
    }

    pub fn has_tabs(&self) -> bool {
        !self.tabs.is_empty()
    }

    /// Each explicit tab gets its own swap layouts. Without explicit tabs, open the template.
    pub fn into_tab_layouts(mut self) -> Vec<TabLayoutInfo> {
        if self.tabs.is_empty() {
            let (tiled, floating) = self.template.unwrap_or_default();
            self.tabs.push((None, tiled, floating));
        }
        let swaps = std::iter::repeat_n(
            (self.swap_tiled_layouts, self.swap_floating_layouts),
            self.tabs.len(),
        );
        let mut tabs = Vec::with_capacity(self.tabs.len());
        for ((tab_name, tiled_layout, floating_layouts), (tiled, floating)) in
            self.tabs.into_iter().zip(swaps)
        {
            tabs.push(TabLayoutInfo {
                tab_index: TabPosition::new(tabs.len()),
                tab_name,
                tiled_layout,
                floating_layouts,
                swap_tiled_layouts: Some(tiled),
                swap_floating_layouts: Some(floating),
            });
        }
        tabs
    }

    pub fn focused_tab_index(&self) -> Option<TabPosition> {
        self.focused_tab_index
    }

    pub fn recursively_add_start_suspended(&mut self, start_suspended: Option<bool>) {
        for (_tab_name, tiled_panes, floating_panes) in self.tabs.iter_mut() {
            tiled_panes.recursively_add_start_suspended(start_suspended);
            for floating_pane in floating_panes.iter_mut() {
                floating_pane.add_start_suspended(start_suspended);
            }
        }
    }
    pub fn recursively_add_start_suspended_including_template(
        &mut self,
        start_suspended: Option<bool>,
    ) {
        if let Some((tiled_panes_template, floating_panes_template)) = self.template.as_mut() {
            tiled_panes_template.recursively_add_start_suspended(start_suspended);
            for floating_pane in floating_panes_template.iter_mut() {
                floating_pane.add_start_suspended(start_suspended);
            }
        }
        for (_tab_name, tiled_panes, floating_panes) in self.tabs.iter_mut() {
            tiled_panes.recursively_add_start_suspended(start_suspended);
            for floating_pane in floating_panes.iter_mut() {
                floating_pane.add_start_suspended(start_suspended);
            }
        }
    }

    pub fn populate_plugin_aliases_in_layout(&mut self, plugin_aliases: &PluginAliases) {
        for tab in self.tabs.iter_mut() {
            tab.1.populate_plugin_aliases_in_layout(plugin_aliases);
            for floating_pane_layout in tab.2.iter_mut() {
                floating_pane_layout.populate_plugin_aliases(plugin_aliases);
            }
        }
        if let Some(template) = self.template.as_mut() {
            template.0.populate_plugin_aliases_in_layout(plugin_aliases);
            for floating_pane_layout in template.1.iter_mut() {
                floating_pane_layout.populate_plugin_aliases(plugin_aliases);
            }
        }
        for swap_tiled_layout in &mut self.swap_tiled_layouts {
            for tiled_pane_layout in swap_tiled_layout.0.values_mut() {
                tiled_pane_layout.populate_plugin_aliases_in_layout(plugin_aliases);
            }
        }
        for swap_floating_layout in &mut self.swap_floating_layouts {
            for floating_pane_layouts in swap_floating_layout.0.values_mut() {
                for floating_pane_layout in floating_pane_layouts {
                    floating_pane_layout.populate_plugin_aliases(plugin_aliases);
                }
            }
        }
    }
    pub fn add_cwd_to_layout(&mut self, cwd: &Path) {
        for (_, tiled_pane_layout, floating_panes) in self.tabs.iter_mut() {
            tiled_pane_layout.add_cwd_to_layout(cwd);
            for floating_pane in floating_panes {
                floating_pane.add_cwd_to_layout(cwd);
            }
        }
        if let Some((tiled_pane_layout, floating_panes)) = self.template.as_mut() {
            tiled_pane_layout.add_cwd_to_layout(cwd);
            for floating_pane in floating_panes {
                floating_pane.add_cwd_to_layout(cwd);
            }
        }
    }
    pub fn pane_count(&self) -> usize {
        let mut pane_count = 0;
        if let Some((tiled_pane_layout, floating_panes)) = self.template.as_ref() {
            pane_count += tiled_pane_layout.pane_count();
            for _ in floating_panes {
                pane_count += 1;
            }
        }
        for (_, tiled_pane_layout, floating_panes) in &self.tabs {
            pane_count += tiled_pane_layout.pane_count();
            for _ in floating_panes {
                pane_count += 1;
            }
        }
        pane_count
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum LayoutError {
    #[error("Not enough room for panes")]
    InsufficientSplitSpace,
    #[error("Not enough room for stacked panes in this layout")]
    InsufficientStackSpace,
    #[error("No room on screen for this layout!")]
    UndersizedPane,
}

fn split_space(
    space_to_split: &PaneGeom,
    layout: &TiledPaneLayout,
    ignore_percent_split_sizes: bool,
    leave_free_area: bool,
    next_stack_id: &mut usize,
) -> Result<Vec<(TiledPaneLayout, PaneGeom)>, LayoutError> {
    let mut sizes = part_sizes(layout, ignore_percent_split_sizes);
    if layout.children_are_stacked {
        // Every member but the expanded one is a single title row, and the expanded one needs
        // MIN_TERMINAL_HEIGHT rows: n members need n - 1 + MIN_TERMINAL_HEIGHT rows.
        let rows = space_to_split.rows.as_usize();
        if sizes.len() > rows.saturating_sub(MIN_TERMINAL_HEIGHT - 1) {
            return Err(LayoutError::InsufficientStackSpace);
        }
    }

    let mut split_geom = Vec::new();
    let (mut current_position, split_dimension_space, inherited_dimension) = match layout
        .children_split_direction
    {
        SplitDirection::Vertical => (space_to_split.x, space_to_split.cols, space_to_split.rows),
        SplitDirection::Horizontal => (space_to_split.y, space_to_split.rows, space_to_split.cols),
    };

    let mut minimums = part_minimums(layout, &sizes);
    if minimums.iter().sum::<usize>() > split_dimension_space.as_usize() {
        return Err(LayoutError::InsufficientSplitSpace);
    }

    // The free area is split off like a pane that takes what the bars leave, but it has no pane
    // that needs a minimum size, and no place in the result.
    let free_area = layout.free_area_index().filter(|_| leave_free_area);
    if let Some(index) = free_area {
        sizes.insert(index, None);
        minimums.insert(index, 0);
    }

    let stacked = if layout.children_are_stacked {
        let stack_id = *next_stack_id;
        *next_stack_id += 1;
        Some(stack_id)
    } else {
        None
    };

    let split_dimensions = part_dimensions(
        &sizes,
        split_dimension_space,
        layout.children_are_stacked,
        &minimums,
    );

    let mut total_pane_size = 0;
    for split_dimension in split_dimensions {
        total_pane_size += split_dimension.as_usize();

        let geom = match layout.children_split_direction {
            SplitDirection::Vertical => PaneGeom {
                x: current_position,
                y: space_to_split.y,
                cols: split_dimension,
                rows: inherited_dimension,
                stacked,
                is_pinned: false,
                logical_position: None,
            },
            SplitDirection::Horizontal => PaneGeom {
                x: space_to_split.x,
                y: current_position,
                cols: inherited_dimension,
                rows: split_dimension,
                stacked,
                is_pinned: false,
                logical_position: None,
            },
        };
        split_geom.push(geom);
        current_position += split_dimension.as_usize();
    }
    adjust_geoms_for_rounding_errors(
        total_pane_size,
        &mut split_geom,
        split_dimension_space,
        layout.children_split_direction,
        &minimums,
    );
    raise_undersized_constraints(
        &mut split_geom,
        split_dimension_space,
        layout.children_split_direction,
        &minimums,
    );
    if let Some(index) = free_area {
        split_geom.remove(index);
    }
    let mut pane_positions = Vec::new();
    let mut pane_positions_with_children = Vec::new();
    if split_geom.len() != layout.children.len() {
        return Err(LayoutError::InsufficientSplitSpace);
    }
    for (part, part_position_and_size) in layout.children.iter().zip(&split_geom) {
        if !part.children.is_empty() {
            let mut part_positions = split_space(
                part_position_and_size,
                part,
                ignore_percent_split_sizes,
                leave_free_area,
                next_stack_id,
            )?;
            // add the only first child to pane_positions only adding the others after all the
            // childfree panes have been added so that the returned vec will be sorted breadth-first
            if !part_positions.is_empty() {
                pane_positions.push(part_positions.remove(0));
            }
            pane_positions_with_children.append(&mut part_positions);
        } else {
            let part = part.clone();
            pane_positions.push((part, *part_position_and_size));
        }
    }
    pane_positions.append(&mut pane_positions_with_children);
    if pane_positions.is_empty() {
        let layout = layout.clone();
        pane_positions.push((layout, *space_to_split));
    }
    Ok(pane_positions)
}

/// The size that each part of `layout`'s split asks for, in order. In a stack, every member but the
/// expanded one is a title row.
fn part_sizes(
    layout: &TiledPaneLayout,
    ignore_percent_split_sizes: bool,
) -> Vec<Option<SplitSize>> {
    let parts = &layout.children;
    if layout.children_are_stacked {
        let expanded = parts
            .iter()
            .position(|part| part.is_expanded_in_stack)
            .unwrap_or(parts.len().saturating_sub(1));
        return (0..parts.len())
            .map(|index| (index != expanded).then_some(SplitSize::Fixed(1)))
            .collect();
    }
    parts
        .iter()
        .map(|part| match part.split_size {
            Some(SplitSize::Percent(_)) if ignore_percent_split_sizes => None,
            split_size => split_size,
        })
        .collect()
}

/// The fewest cells that each part of `layout`'s split can have, in order: its fixed size, or the
/// room for all the panes in it.
fn part_minimums(layout: &TiledPaneLayout, sizes: &[Option<SplitSize>]) -> Vec<usize> {
    layout
        .children
        .iter()
        .zip(sizes)
        .map(|(part, size)| match size {
            Some(SplitSize::Fixed(cells)) => *cells,
            _ => minimum_cells(part, layout.children_split_direction),
        })
        .collect()
}

/// The fewest cells along `direction` that hold all of `layout`'s panes.
fn minimum_cells(layout: &TiledPaneLayout, direction: SplitDirection) -> usize {
    if layout.children.is_empty() {
        match direction {
            SplitDirection::Horizontal => MIN_TERMINAL_HEIGHT,
            SplitDirection::Vertical => MIN_TERMINAL_WIDTH,
        }
    } else if layout.children_split_direction == direction {
        part_minimums(layout, &part_sizes(layout, false))
            .iter()
            .sum()
    } else {
        layout
            .children
            .iter()
            .map(|part| minimum_cells(part, direction))
            .max()
            .unwrap_or_default()
    }
}

/// The size of each part of a split along the split's direction, in order.
///
/// A percentage is a share of the split that directly holds the part, less the split's fixed
/// parts. Saved sessions and `dump-layout` write it that way (`get_split_sizes` in
/// `yinz-session`). The parts without a size share equally what the percentages leave. The
/// constraint of a part is its share of the whole tab all the same, because the pane resizer lays
/// a tab out by those.
///
/// Each part gets at least its minimum of `minimums`, for which `split_space` has checked that
/// there is room. This and rounding leave some cells to `adjust_geoms_for_rounding_errors`.
fn part_dimensions(
    sizes: &[Option<SplitSize>],
    split: Dimension,
    stacked: bool,
    minimums: &[usize],
) -> Vec<Dimension> {
    let Some(split_share) = split.as_percent() else {
        return fixed_part_cells(sizes, split.as_usize(), minimums)
            .into_iter()
            .zip(sizes)
            .map(|(cells, size)| {
                if stacked && size.is_none() {
                    // The expanded member's constraint sizes the whole stack for the pane
                    // resizer (`PaneGeom::is_expanded_in_stack`), so it holds the stack's
                    // fixed height while the member fills the rows the title rows leave.
                    let mut dimension = split;
                    dimension.set_inner(cells);
                    dimension
                } else {
                    Dimension::fixed(cells)
                }
            })
            .collect();
    };
    let flexible_cells = split.as_usize().saturating_sub(fixed_cells(sizes));
    let percentages = total_percent(sizes);
    let unsized_parts = sizes.iter().filter(|size| size.is_none()).count();
    // Percentages alone fill a split inside another one in their ratio. The truncated ones of a
    // saved layout can add up to less than 100, and a layout can also give shares of the tab,
    // such as 25% twice in one half. In a split as large as the tab, the constraints keep the
    // percentages as they were given and the last pane takes the cells they leave.
    let whole = if unsized_parts == 0 && percentages > 0.0 && split_share < 100.0 {
        percentages
    } else {
        100.0
    };
    let part = |percent: f64, parts: f64, minimum: usize| {
        let mut dimension = Dimension::percent(split_share * percent / whole / parts);
        let cells = share_of_cells(flexible_cells, percent, whole * parts);
        dimension.set_inner(cells.max(minimum));
        dimension
    };
    sizes
        .iter()
        .zip(minimums)
        .map(|(size, &minimum)| match size {
            Some(SplitSize::Fixed(cells)) => Dimension::fixed(*cells),
            Some(SplitSize::Percent(percent)) => part(*percent as f64, 1.0, minimum),
            None => part(
                (100.0 - percentages).max(0.0),
                unsized_parts as f64,
                minimum,
            ),
        })
        .collect()
}

/// Cells for each part of a split that has a fixed number of `cells`, in order.
///
/// Such a split has no share of the tab to divide, so its parts are fixed as well. The parts
/// without a size share equally what the others leave, and percentages alone fill the split in
/// their ratio. The remainder goes to the last part without a size, else to the last
/// percentage. Each of them gets at least its minimum of `minimums`, for which `split_space` has
/// checked that there is room, and larger ones give up the cells this takes.
fn fixed_part_cells(sizes: &[Option<SplitSize>], cells: usize, minimums: &[usize]) -> Vec<usize> {
    let flexible_cells = cells.saturating_sub(fixed_cells(sizes));
    let unsized_parts = sizes.iter().filter(|size| size.is_none()).count();
    let whole = if unsized_parts == 0 {
        total_percent(sizes)
    } else {
        100.0
    };
    let mut parts: Vec<usize> = sizes
        .iter()
        .zip(minimums)
        .map(|(size, &minimum)| match size {
            Some(SplitSize::Fixed(cells)) => *cells,
            Some(SplitSize::Percent(percent)) => {
                share_of_cells(flexible_cells, *percent as f64, whole).max(minimum)
            },
            None => 0,
        })
        .collect();
    let free = cells.saturating_sub(parts.iter().sum());
    if let Some(share) = free.checked_div(unsized_parts) {
        for ((part, _), &minimum) in parts
            .iter_mut()
            .zip(sizes)
            .zip(minimums)
            .filter(|((_, size), _)| size.is_none())
        {
            *part = share.max(minimum);
        }
    }

    let taken: usize = parts.iter().sum();
    let is_flexible = |size: &Option<SplitSize>| !matches!(size, Some(SplitSize::Fixed(_)));
    if let Some(last) = sizes
        .iter()
        .rposition(Option::is_none)
        .or_else(|| sizes.iter().rposition(is_flexible))
    {
        parts[last] += cells.saturating_sub(taken);
    }
    let mut excess = taken.saturating_sub(cells);
    // A fixed part is at its minimum already.
    for (part, &minimum) in parts.iter_mut().zip(minimums).rev() {
        let given_up = excess.min(part.saturating_sub(minimum));
        *part -= given_up;
        excess -= given_up;
    }
    parts
}

fn fixed_cells(sizes: &[Option<SplitSize>]) -> usize {
    sizes
        .iter()
        .map(|size| match size {
            Some(SplitSize::Fixed(cells)) => *cells,
            _ => 0,
        })
        .sum()
}

fn total_percent(sizes: &[Option<SplitSize>]) -> f64 {
    sizes
        .iter()
        .map(|size| match size {
            Some(SplitSize::Percent(percent)) => *percent as f64,
            _ => 0.0,
        })
        .sum()
}

/// `part` of `whole` of the cells, rounded down.
fn share_of_cells(cells: usize, part: f64, whole: f64) -> usize {
    // Multiplied first, so that whole results are exact: 19.0 / 99.0 * 297.0 is below 57.
    (cells as f64 * part / whole) as usize
}

fn adjust_geoms_for_rounding_errors(
    total_pane_size: usize,
    split_geoms: &mut [PaneGeom],
    split_dimension_space: Dimension,
    children_split_direction: SplitDirection,
    minimums: &[usize],
) {
    if total_pane_size < split_dimension_space.as_usize() {
        // add extra space from rounding errors to the last pane

        let increase_by = split_dimension_space
            .as_usize()
            .saturating_sub(total_pane_size);
        let position_of_last_flexible_geom = split_geoms
            .iter()
            .rposition(|s_g| s_g.is_flexible_in_direction(children_split_direction));
        if let Some(mut flexible_geom_and_following_geoms) =
            position_of_last_flexible_geom.map(|p| split_geoms.iter_mut().skip(p))
        {
            if let Some(flexible_geom) = flexible_geom_and_following_geoms.next() {
                match children_split_direction {
                    SplitDirection::Vertical => flexible_geom.cols.increase_inner(increase_by),
                    SplitDirection::Horizontal => flexible_geom.rows.increase_inner(increase_by),
                }
            }
            for following_geom in flexible_geom_and_following_geoms {
                match children_split_direction {
                    SplitDirection::Vertical => {
                        following_geom.x += increase_by;
                    },
                    SplitDirection::Horizontal => {
                        following_geom.y += increase_by;
                    },
                }
            }
        }
    } else if total_pane_size > split_dimension_space.as_usize() {
        // Fixed UI rows can leave more rounding excess than the last pane can absorb.
        let mut remaining = total_pane_size - split_dimension_space.as_usize();
        for (index, &minimum) in minimums.iter().enumerate().rev() {
            let dimension = match children_split_direction {
                SplitDirection::Vertical => &mut split_geoms[index].cols,
                SplitDirection::Horizontal => &mut split_geoms[index].rows,
            };
            if !dimension.is_percent() {
                continue;
            }
            let decrease_by = remaining.min(dimension.as_usize().saturating_sub(minimum));
            dimension.decrease_inner(decrease_by);
            for following_geom in split_geoms.iter_mut().skip(index + 1) {
                match children_split_direction {
                    SplitDirection::Vertical => {
                        following_geom.x = following_geom.x.saturating_sub(decrease_by)
                    },
                    SplitDirection::Horizontal => {
                        following_geom.y = following_geom.y.saturating_sub(decrease_by)
                    },
                }
            }
            remaining -= decrease_by;
            if remaining == 0 {
                break;
            }
        }
    }
}

/// Make the constraints of a split's parts agree with their cells, if a part would otherwise lose
/// its minimum.
///
/// The pane resizer lays the tab out again by the constraints alone and rounds to whole cells. A
/// share that still rounds to the minimum stays as it was given, so that a tab that is saved and
/// restored again and again keeps its shares.
fn raise_undersized_constraints(
    split_geoms: &mut [PaneGeom],
    split: Dimension,
    direction: SplitDirection,
    minimums: &[usize],
) {
    let Some(split_share) = split.as_percent() else {
        return;
    };
    let mut parts: Vec<(&mut Dimension, f64, usize)> = split_geoms
        .iter_mut()
        .zip(minimums)
        .filter_map(|(geom, &minimum)| {
            let part = match direction {
                SplitDirection::Vertical => &mut geom.cols,
                SplitDirection::Horizontal => &mut geom.rows,
            };
            let share = part.as_percent()?;
            Some((part, share, minimum))
        })
        .collect();
    let cells: usize = parts.iter().map(|(part, ..)| part.as_usize()).sum();
    let keeps_minimum = |(_, share, minimum): &(_, f64, usize)| {
        (cells as f64 * share / split_share).round() >= *minimum as f64
    };
    if !parts.iter().all(keeps_minimum) {
        for (part, ..) in &mut parts {
            part.set_percent(split_share * part.as_usize() as f64 / cells as f64);
        }
    }
}

#[cfg(test)]
#[path = "unit/layout_tests.rs"]
mod layout_tests;
