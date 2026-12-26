use super::*;
use std::hash::{Hash, Hasher};
use yinz_config::editor::{self, find_node, Disk};
use yinz_ipc::consts::validate_session_name;
use yinz_process::command::{command_exists, editor_program_and_args};
use yinz_types::configuration::{
    timing, ConfigurationSnapshot, Destination, Edit, Node, Patch, MISSING_PLUGIN,
};
use yinz_types::input::command::RunCommand;
use yinz_types::input::layout::RunPluginLocation;
use yinz_types::input::options::copy_program_and_args;

const RUNNERS: &str = "plugin_runners";

/// When changes take effect in the sections where that is not [`timing::SESSION`].
const SECTION_TIMING: [(&str, &str); 4] = [
    ("env", timing::NEXT_SESSION),
    ("plugins", timing::NEW_PLUGINS),
    ("overlay_tab_plugins", timing::OPEN_OVERLAYS),
    (RUNNERS, timing::RUNNERS),
];

/// What the editor says about a value that a running session does not take from an edit.
struct SavedOnly {
    timing: &'static str,
    /// Why a session edit is refused.
    refusal: &'static str,
    /// What happens after a permanent save.
    notice: &'static str,
}

const SAVED_ONLY: [SavedOnly; 6] = [
    SavedOnly {
        timing: timing::NEXT_SESSION,
        refusal: "it takes effect on next session start",
        notice: "startup settings take effect on next session start",
    },
    SavedOnly {
        timing: timing::NEXT_CLIENT,
        refusal: "it takes effect on next client start",
        notice: "startup settings take effect on next client start",
    },
    SavedOnly {
        timing: timing::OPEN_WINDOWS,
        refusal: "Yinz windows read saved settings only",
        notice: "open Yinz windows on the session's computer update now",
    },
    SavedOnly {
        timing: timing::NEW_WINDOWS,
        refusal: "Yinz windows read saved settings only",
        notice: "window startup settings apply to windows opened later",
    },
    SavedOnly {
        timing: timing::COMMANDS,
        refusal: "only commands outside a session read it",
        notice: "commands that you run from now on use the saved value",
    },
    SavedOnly {
        timing: timing::RUNNERS,
        refusal: "it applies to plugins started after saving",
        notice: "plugins started from now on use the saved runners",
    },
];

/// The permanent-only values that an edit of the `touched` paths changes, by timing.
///
/// `changed` tells whether the edit changes the value at a path. It decides for a section entry
/// that is replaced as a whole, because the session does take the rest of that entry.
fn saved_only(
    catalog: &[editor::Setting],
    touched: &[Vec<String>],
    changed: impl Fn(&[String]) -> bool,
) -> Vec<&'static SavedOnly> {
    let affects = |setting: &editor::Setting| {
        let full = setting.full_path();
        touched.iter().any(|path| {
            path.starts_with(&full)
                || full.starts_with(path)
                    && path.first().is_some_and(|root| {
                        !editor::SECTIONS.contains(&root.as_str()) || changed(&full)
                    })
        })
    };
    let sections = SECTION_TIMING.into_iter().filter(|(section, _)| {
        touched
            .iter()
            .any(|path| path.first().is_some_and(|root| root == section))
    });
    let timings: Vec<_> = catalog
        .iter()
        .filter(|setting| timing::permanent_only(setting.timing) && affects(setting))
        .map(|setting| setting.timing)
        .chain(sections.map(|(_, timing)| timing))
        .collect();
    SAVED_ONLY
        .iter()
        .filter(|saved| timings.contains(&saved.timing))
        .collect()
}

/// Whether native windows have to read their settings again once `edit` has been applied.
pub(crate) fn saves_window_settings(edit: &Edit) -> bool {
    edit.destination == Destination::Permanent
        && !edit.preview
        && edit
            .patches
            .iter()
            .map(|patch| &patch.path)
            .chain(&edit.reset)
            .any(|path| path.first().is_some_and(|root| root == "terminal"))
}

/// Refuse values that the parser takes but that a later start of Yinz or a session cannot use.
///
/// Only what `patches` set is checked, so a bad value that is already there does not block
/// other edits. `config` is the configuration that they are applied to.
fn check_usable_values(
    config: &Config,
    patches: &[Patch],
    layout_dir: Option<&Path>,
) -> Result<(), String> {
    let sets = |name: &str| {
        patches
            .iter()
            .any(|patch| patch.node.is_some() && patch.path == [name])
    };
    let checked = [
        "default_shell",
        "scrollback_editor",
        "copy_command",
        "default_cwd",
        "layout_dir",
        "user_plugin_dir",
        "session_name",
    ]
    .map(sets);
    if !checked.contains(&true) {
        return Ok(());
    }
    let [shell, editor, copy, folder, layouts, plugins, session_name] = checked;
    let options = editor::apply_in(config, patches, layout_dir)?.options;
    if shell
        && let Some(TerminalAction::RunCommand(command)) =
            thread_bus::default_shell_action(&options)
    {
        check_program(&command)?;
    }
    if editor && let Some(editor) = options.scrollback_editor {
        let (command, args) = editor_program_and_args(editor);
        check_program(&RunCommand {
            command,
            args,
            ..Default::default()
        })?;
    }
    if copy && let Some(copy) = &options.copy_command {
        let (command, args) = copy_program_and_args(copy);
        check_program(&RunCommand {
            command: command.into(),
            args,
            ..Default::default()
        })?;
    }
    // A session that cannot open in its starting folder opens where Yinz was started, without a
    // message. An empty value asks for that.
    if folder
        && let Some(folder) = &options.default_cwd
        && !folder.as_os_str().is_empty()
    {
        check_folder("starting folder", folder)?;
    }
    // Without a message, the layouts of a folder that cannot be read are not in any list.
    if layouts && let Some(folder) = &options.layout_dir {
        check_folder("layouts folder", folder)?;
        std::fs::read_dir(folder).map_err(|error| {
            format!("Yinz cannot read the folder {}: {error}", folder.display())
        })?;
    }
    // Plugins that a key or a command names by a relative path would not load.
    if plugins && let Some(folder) = &options.user_plugin_dir {
        check_folder("plugins folder", folder)?;
    }
    if session_name && let Some(name) = &options.session_name {
        validate_session_name(name.as_str())?;
    }
    Ok(())
}

fn check_program(command: &RunCommand) -> Result<(), String> {
    if command_exists(command) {
        return Ok(());
    }
    if command.command.as_os_str().is_empty() {
        return Err("The command has to start with the name of a program".into());
    }
    Err(format!(
        "Yinz cannot find the program {}",
        command.command.display()
    ))
}

/// `~` is not expanded, and another relative path depends on where Yinz is started.
fn check_folder(label: &str, folder: &Path) -> Result<(), String> {
    let name = folder.display();
    if folder.as_os_str().is_empty() {
        return Err(format!(
            "The {label} needs a full path that starts with /, not an empty one"
        ));
    }
    if !folder.is_absolute() {
        return Err(format!(
            "The {label} needs a full path that starts with /, not {name}"
        ));
    }
    if !folder.is_dir() {
        return Err(format!("Yinz cannot find the folder {name}"));
    }
    Ok(())
}

/// The plugins that the node at `path` names, where a file that is not there goes unnoticed.
/// Background plugins and overlay tabs are refused without their file.
fn named_plugins<'a>(path: &[String], node: Option<&'a Node>) -> Vec<&'a str> {
    let entries = match (path.len(), node) {
        (1, Some(section)) => &section.children[..],
        (2, Some(entry)) => std::slice::from_ref(entry),
        _ => &[],
    };
    let named = |entry: &'a Node| match path[0].as_str() {
        "plugins" => entry.properties.get("location")?.as_str(),
        "hooks" => entry.arguments.first()?.as_str(),
        "plugin_text_sizes" => Some(entry.name.as_str()),
        _ => None,
    };
    entries.iter().filter_map(named).collect()
}

/// Whether `patches` add a plugin file that is not there to the configuration `nodes`.
fn adds_missing_plugin(nodes: &[Node], patches: &[Patch]) -> bool {
    let is_missing = |plugin: &str| {
        let run = yinz_runtime::plugin_location::run_plugin_from_url(plugin);
        let Ok(RunPluginLocation::File(path)) = run.map(|run| run.location) else {
            return false;
        };
        let path = yinz_runtime::plugin_location::path_on_this_host(&path);
        path.is_absolute() && matches!(path.try_exists(), Ok(false))
    };
    patches.iter().any(|patch| {
        let old = named_plugins(&patch.path, find_node(nodes, &patch.path));
        let new = named_plugins(&patch.path, patch.node.as_ref());
        let mut added = new.into_iter().filter(|plugin| !old.contains(plugin));
        added.any(is_missing)
    })
}

/// The nodes of `config`. The colors of every theme take longer than the rest of an edit, so they
/// are there only if one of the paths is about a theme.
fn nodes_at(config: &Config, paths: &[Vec<String>]) -> Result<Vec<Node>, String> {
    let mut roots = paths.iter().filter_map(|path| path.first());
    if roots.any(|root| root == "themes") {
        editor::document(config)
    } else {
        editor::inspection_document(config, None, false)
    }
}

/// `config` with the values that `saved` has at the edited paths, and the layouts it read there.
fn take_saved(
    config: &Config,
    saved: &Config,
    patches: &[Patch],
    layout_dir: Option<&Path>,
) -> Result<Config, String> {
    let mut config = config.clone();
    // Part of a runner is not valid alone, so a table without that runner takes all of it.
    for patch in patches {
        if let [root, name, _, ..] = patch.path.as_slice()
            && root == RUNNERS
            && !config.plugin_runners.contains_key(name)
            && let Some(runner) = saved.plugin_runners.get(name)
        {
            config.plugin_runners.insert(name.clone(), runner.clone());
        }
    }
    editor::apply_from(&config, patches, layout_dir, saved)
}

/// [`Disk::managed`] as it will be once `fragment` has been written.
fn managed_after(disk: &Disk, fragment: &str) -> Result<Vec<Vec<String>>, String> {
    let path = disk
        .overlay
        .join(yinz_config::config::MANAGED_CONFIG_FILE_NAME);
    let source = disk.files.get(&path).and_then(Option::as_deref);
    let merge = || {
        let mut managed = source
            .unwrap_or_default()
            .parse()
            .context("reading the saved settings")?;
        let edits = fragment.parse().context("reading the edits")?;
        yinz_config::config::merge_kdl_fragment(&mut managed, &edits);
        Ok(managed.to_string())
    };
    let merged = merge().map_err(|error: anyhow::Error| format!("{error:#}"))?;
    editor::managed_paths(&merged)
}

/// The debug representation of a theme library pretty-prints every color of every theme.
/// Hash the actual colors in name order, independent of the library's hash map order.
fn hash_configuration(config: &Config, hash: &mut impl Hasher) {
    let mut rest = config.clone();
    let themes = std::mem::take(&mut rest.themes);
    let sorted: BTreeMap<_, _> = themes.inner().iter().collect();
    sorted.hash(hash);
    format!("{rest:?}").hash(hash);
}

impl SessionConfiguration {
    fn editor_revision(&self, disk: &Disk) -> String {
        let mut hash = std::collections::hash_map::DefaultHasher::new();
        disk.hash(&mut hash);
        hash_configuration(&self.saved_config, &mut hash);
        let clients: BTreeMap<_, _> = self.runtime_config.iter().collect();
        clients.len().hash(&mut hash);
        for (client, config) in clients {
            client.hash(&mut hash);
            hash_configuration(config, &mut hash);
            // The inspected layer includes shared aliases and session overrides.
            let effective = self.editor_effective.get(client).unwrap_or(config);
            editor::relative_plugin_locations(effective).hash(&mut hash);
        }
        self.detached_runtime_config.is_some().hash(&mut hash);
        if let Some(config) = &self.detached_runtime_config {
            hash_configuration(config, &mut hash);
        }
        // Shared declarations, clear-defaults and aliases outlive the client that set them.
        format!("{:?}", self.background_plugins).hash(&mut hash);
        format!("{:?}", self.runners).hash(&mut hash);
        format!("{:?}", self.editor_overrides).hash(&mut hash);
        format!("{:016x}", hash.finish())
    }

    fn editor_snapshot(
        &self,
        disk: &Disk,
        notice: &str,
        theme: Option<&str>,
    ) -> Result<ConfigurationSnapshot, String> {
        let (_, saved, _) = disk.preview(&[], &[])?;
        let revision = self.editor_revision(disk);
        self.snapshot_with(&saved, disk.managed()?, revision, notice, theme)
    }

    fn snapshot_with(
        &self,
        saved: &Config,
        managed: Vec<Vec<String>>,
        revision: String,
        notice: &str,
        theme: Option<&str>,
    ) -> Result<ConfigurationSnapshot, String> {
        let clients = self
            .runtime_config
            .keys()
            .map(|client| {
                Ok((
                    client.to_string(),
                    editor::inspection_document(
                        &self.get_client_configuration(client),
                        theme,
                        true,
                    )?,
                ))
            })
            .collect::<Result<BTreeMap<_, _>, String>>()?;
        Ok(ConfigurationSnapshot {
            revision,
            catalog: editor::catalog().into_iter().map(Into::into).collect(),
            saved: editor::inspection_document(saved, theme, false)?,
            clients,
            overrides: self.editor_overrides.clone(),
            notice: notice.into(),
            actions: editor::action_templates(saved)?,
            action_properties: editor::snapshot_action_properties(),
            action_children: editor::action_children(),
            sections: editor::SECTIONS.iter().map(|&name| name.into()).collect(),
            section_timing: SECTION_TIMING
                .map(|(section, timing)| (section.into(), timing.into()))
                .into(),
            templates: editor::templates(saved)?,
            managed,
        })
    }

    /// Bring the live runner table, and the baseline that disk changes are compared with, in line
    /// with a permanent edit. Runners that it does not name keep their runtime definitions.
    fn take_saved_runners(
        &mut self,
        saved: &Config,
        mut patches: Vec<Patch>,
    ) -> Result<(), String> {
        patches.retain(|patch| patch.path.first().is_some_and(|root| root == RUNNERS));
        if patches.is_empty() {
            return Ok(());
        }
        let take = |runners: &PluginRunners| {
            let table = Config {
                plugin_runners: runners.clone(),
                ..Default::default()
            };
            Ok::<_, String>(take_saved(&table, saved, &patches, None)?.plugin_runners)
        };
        if let Some(baseline) = &mut self.runner_only_baseline {
            *baseline = take(baseline)?;
        }
        self.install_runners(take(&self.runners)?);
        Ok(())
    }

    /// `config` with the session's overrides, whose layouts are the ones that were read when the
    /// overrides were made.
    pub(super) fn with_editor_overrides(&self, config: &Config) -> Result<Config, String> {
        let patches = &self.editor_overrides;
        if patches.is_empty() {
            return editor::apply_in(config, patches, None);
        }
        let layout_dir = self.layout_dir();
        match &self.override_source {
            Some(source) => editor::apply_from(config, patches, layout_dir.as_deref(), source),
            None => editor::apply_in(config, patches, layout_dir.as_deref()),
        }
    }

    /// Read the layouts of all overrides again, for a reload of the configuration.
    pub(super) fn read_editor_overrides(&mut self) -> Result<(), String> {
        self.override_source = None;
        if !self.editor_overrides.is_empty() {
            self.override_source = Some(self.with_editor_overrides(&self.saved_config)?);
        }
        Ok(())
    }

    pub(super) fn apply_editor_overrides(&self, config: Config) -> Config {
        match self.with_editor_overrides(&config) {
            Ok(config) => config,
            Err(error) => {
                log::error!("Cannot apply configuration overrides: {error}");
                config
            },
        }
    }
}

struct StagedEdit<'a> {
    state: SessionConfiguration,
    write: Option<PendingWrite<'a>>,
    changes: Vec<(ClientId, Config)>,
    notice: String,
}

struct PendingWrite<'a> {
    disk: &'a Disk,
    fragment: String,
    saved: Config,
    underlay: Config,
}

impl SessionMetaData {
    pub(crate) fn apply_palette_theme(
        &mut self,
        client: ClientId,
        request: uuid::Uuid,
        name: &str,
        permanent: bool,
        cancelled: &std::sync::atomic::AtomicBool,
    ) -> Result<(), String> {
        if !self.senders.session.owns_attachment(client) {
            return Err("Theme selection was cancelled".into());
        }
        // A session-only selection uses the live theme library. A drop-in may
        // have replaced a primary theme directory that the editor cannot load.
        let disk = permanent.then(|| self.editor_disk()).transpose()?;
        let mut current = self.session_configuration.get_client_configuration(&client);
        // A dark/light pair in the session theme outranks the static theme, so saving a
        // theme replaces it too, even when this client's own config has no pair.
        let source = &self
            .session_configuration
            .application_theme_source()
            .options;
        if current.options.theme_dark.is_none() {
            current.options.theme_dark = source.theme_dark.clone();
        }
        if current.options.theme_light.is_none() {
            current.options.theme_light = source.theme_light.clone();
        }
        let fragment = theme_fragment(&current, name).map_err(|e| e.to_string())?;
        let options = Config::from_kdl(&fragment, None).map_err(|e| e.to_string())?;
        let mut patches: Vec<_> = editor::document(&options)?
            .into_iter()
            .filter(|n| matches!(n.name.as_str(), "theme" | "theme_dark" | "theme_light"))
            .map(|node| Patch {
                reset: false,
                path: vec![node.name.clone()],
                node: Some(node),
            })
            .collect();
        let place = if permanent { "saved" } else { "this session" };
        let mut message = format!("Theme: {name} ({place})");
        if let Some(disk) = &disk
            && let Some(theme) = self.unsaved_theme(disk, &current, name)?
        {
            patches.push(theme);
            message.push_str(&format!(". The theme {name} is saved too."));
        }
        let edit = Edit {
            // This edit is created and applied in one server turn; only editor drafts need revisions.
            revision: String::new(),
            destination: if permanent {
                Destination::Permanent
            } else {
                Destination::Session
            },
            patches,
            reset: vec![],
            preview: false,
        };
        let reply = Some((client, request, message));
        self.apply_configuration_edit(disk.as_ref(), edit, Some(cancelled), reply)?;
        Ok(())
    }

    /// What saves a theme that only the session has. The next one would not find it by its name.
    fn unsaved_theme(
        &self,
        disk: &Disk,
        current: &Config,
        name: &str,
    ) -> Result<Option<Patch>, String> {
        let known = &self.session_configuration.saved_config.themes;
        if known.get_theme(name).is_some() || current.themes.get_theme(name).is_none() {
            return Ok(None);
        }
        if disk.preview(&[], &[])?.1.themes.get_theme(name).is_some() {
            return Ok(None);
        }
        let path = vec!["themes".to_owned(), name.to_owned()];
        let nodes = editor::inspection_document(current, Some(name), false)?;
        Ok(find_node(&nodes, &path).cloned().map(|node| Patch {
            reset: false,
            path,
            node: Some(node),
        }))
    }

    fn editor_disk(&self) -> Result<Disk, String> {
        Disk::read(
            self.config_file_path.as_deref(),
            self.config_dir.as_deref(),
            &self.config_search().map_err(|error| format!("{error:#}"))?,
        )
    }

    pub(crate) fn configuration_revision(&self) -> Result<String, String> {
        Ok(self
            .session_configuration
            .editor_revision(&self.editor_disk()?))
    }

    pub(crate) fn inspect_configuration(
        &self,
        theme: Option<&str>,
    ) -> Result<ConfigurationSnapshot, String> {
        self.session_configuration
            .editor_snapshot(&self.editor_disk()?, "", theme)
    }

    pub(crate) fn configuration_editor(
        &mut self,
        edit: Option<Edit>,
    ) -> Result<ConfigurationSnapshot, String> {
        let disk = self.editor_disk()?;
        let Some(edit) = edit else {
            return self.session_configuration.editor_snapshot(&disk, "", None);
        };
        if edit.revision != self.session_configuration.editor_revision(&disk) {
            return Err("Configuration changed. Reload before applying your draft.".into());
        }
        if edit.preview {
            return self.preview_configuration_edit(&disk, edit);
        }
        let notice = self.apply_configuration_edit(Some(&disk), edit, None, None)?;
        let disk = self.editor_disk()?;
        self.session_configuration
            .editor_snapshot(&disk, &notice, None)
    }

    /// The configuration `edit` would produce. Nothing is written, stored or announced.
    fn preview_configuration_edit(
        &self,
        disk: &Disk,
        edit: Edit,
    ) -> Result<ConfigurationSnapshot, String> {
        let revision = edit.revision.clone();
        let staged = self.stage_configuration_edit(Some(disk), edit, false)?;
        let (saved, managed) = match staged.write {
            Some(write) => (write.saved, managed_after(disk, &write.fragment)?),
            None => (disk.preview(&[], &[])?.1, disk.managed()?),
        };
        staged
            .state
            .snapshot_with(&saved, managed, revision, "", None)
    }

    /// Whether session `patches` give `path` a value that no client has and that is not saved.
    fn session_edit_changes(&self, patches: &[Patch], path: &[String]) -> bool {
        let state = &self.session_configuration;
        let current: Vec<_> = state
            .runtime_config
            .keys()
            .map(|client| state.get_client_configuration(client))
            .chain([state.saved_config.clone()])
            .filter_map(|config| nodes_at(&config, &[path.to_vec()]).ok())
            .collect();
        patches
            .iter()
            .filter(|patch| path.starts_with(&patch.path))
            .any(|patch| {
                let node = patch.node.as_ref();
                let value = node.and_then(|n| find_node(&n.children, &path[patch.path.len()..]));
                current.iter().all(|nodes| find_node(nodes, path) != value)
            })
    }

    /// Check an edit and compute its result on a copy of the session state.
    fn stage_configuration_edit<'a>(
        &self,
        disk: Option<&'a Disk>,
        mut edit: Edit,
        theme_picker: bool,
    ) -> Result<StagedEdit<'a>, String> {
        if edit.patches.len() + edit.reset.len() > 1024 {
            return Err("Too many configuration edits".into());
        }
        edit.patches = editor::normalize_patches(&edit.patches)?;
        edit.reset = edit
            .reset
            .iter()
            .map(|path| editor::expand_binding_paths(path))
            .collect::<Result<Vec<_>, _>>()?
            .into_iter()
            .flatten()
            .collect();
        let mut staged = self.session_configuration.clone();
        let touched: Vec<_> = edit
            .patches
            .iter()
            .map(|p| p.path.clone())
            .chain(edit.reset.iter().cloned())
            .collect();
        let catalog = editor::catalog();
        if edit.destination == Destination::Session {
            let changed = |path: &[String]| self.session_edit_changes(&edit.patches, path);
            if let Some(saved) = saved_only(&catalog, &touched, changed).first() {
                return Err(format!(
                    "This setting can only be saved permanently; {}",
                    saved.refusal
                ));
            }
        }
        let layout_dir = staged.layout_dir();
        let layout_dir = layout_dir.as_deref();
        let saved_config = &self.session_configuration.saved_config;
        check_usable_values(saved_config, &edit.patches, layout_dir)?;
        let now = staged.with_editor_overrides(saved_config)?;
        let misses_plugin = adds_missing_plugin(&nodes_at(&now, &touched)?, &edit.patches);
        staged
            .editor_overrides
            .retain(|p| !touched.iter().any(|path| p.path.starts_with(path)));
        for path in &touched {
            if staged
                .editor_overrides
                .iter()
                .any(|p| path.starts_with(&p.path))
            {
                staged.editor_overrides.push(Patch {
                    path: path.clone(),
                    node: None,
                    reset: true,
                });
            }
        }
        if edit.destination == Destination::Session {
            staged.editor_overrides.extend(edit.patches.clone());
        }
        let mut notice = "Applied to this session, including future clients".to_owned();
        if edit.destination == Destination::Session {
            editor::refuse_held_edits(&self.session_configuration.saved_config, &edit.patches)?;
            let source = staged
                .override_source
                .as_ref()
                .unwrap_or(&staged.saved_config);
            let source = editor::apply_in(source, &edit.patches, layout_dir)?;
            staged.override_source = Some(source);
        }
        if staged.editor_overrides.is_empty() {
            staged.override_source = None;
        }
        let write = if edit.destination == Destination::Permanent {
            let disk = disk.ok_or("Permanent edits require the saved configuration")?;
            let (fragment, saved, underlay) = disk.preview(&edit.patches, &edit.reset)?;
            editor::refuse_held_edits(&underlay, &edit.patches)?;
            // Keep client-specific values; only the submitted paths are reconciled with disk.
            let saved_nodes = nodes_at(&saved, &touched)?;
            let saved_patches: Vec<_> = touched
                .iter()
                .map(|path| Patch {
                    reset: false,
                    path: path.clone(),
                    node: find_node(&saved_nodes, path).cloned(),
                })
                .collect();
            if touched.iter().any(|path| {
                matches!(
                    path.first().map(String::as_str),
                    Some("plugins" | "load_plugins")
                )
            }) {
                let mut background = staged.saved_config.clone();
                if let Some(current) = &staged.background_plugins {
                    background.background_plugins = current.declarations.clone();
                    background.background_plugins_cleared = current.cleared;
                    background.plugins.merge(current.aliases.clone());
                }
                staged.background_plugins = Some(BackgroundPluginConfiguration::from_config(
                    &editor::apply_from(&background, &saved_patches, layout_dir, &saved)?,
                ));
            }
            staged.materialize_application_theme_source();
            staged.saved_config = saved.clone();
            // The watcher's reload of this write is suppressed, so the session theme source
            // takes the saved values here, like every runtime config.
            for config in staged
                .runtime_config
                .values_mut()
                .chain(staged.detached_runtime_config.iter_mut())
                .chain(staged.application_theme_source.iter_mut())
                .chain(staged.disk_view.iter_mut())
            {
                *config = take_saved(config, &saved, &saved_patches, layout_dir)?;
            }
            staged.take_saved_runners(&saved, saved_patches)?;
            notice = "Saved permanently".into();
            if !theme_picker {
                let (_, previous_saved, _) = disk.preview(&[], &[])?;
                let expected = editor::apply_in(&previous_saved, &edit.patches, layout_dir)?;
                let expected_nodes = nodes_at(&expected, &touched)?;
                if edit.patches.iter().any(|p| {
                    find_node(&saved_nodes, &p.path) != find_node(&expected_nodes, &p.path)
                }) {
                    notice.push_str("; another configuration layer overrides part of this change");
                }
                let changed = |path: &[String]| {
                    nodes_at(&previous_saved, &touched)
                        .is_ok_and(|nodes| find_node(&nodes, path) != find_node(&saved_nodes, path))
                };
                for saved in saved_only(&catalog, &touched, changed) {
                    notice.push_str("; ");
                    notice.push_str(saved.notice);
                }
            }
            Some(PendingWrite {
                disk,
                fragment,
                saved,
                underlay,
            })
        } else {
            None
        };
        let mut changes = vec![];
        let search = self.config_search().map_err(|error| format!("{error:#}"))?;
        let validate_background_plugins = |config: &Config| {
            validate_background_plugins(
                config,
                self.config_dir.as_deref(),
                &search,
                staged.site_plugin_dir.as_deref(),
            )
        };
        staged.editor_effective.clear();
        for client in staged.runtime_config.keys().chain(
            staged
                .detached_runtime_config
                .as_ref()
                .map(|_| &ClientId::NONE),
        ) {
            let base = staged.base_client_configuration(client);
            let effective = staged.with_editor_overrides(&base)?;
            if staged.runtime_config.contains_key(client) {
                staged.editor_effective.insert(*client, effective.clone());
            }
            let effective = effective
                .resolve_plugin_repositories(
                    self.config_file_path.as_deref(),
                    self.config_dir.as_deref(),
                    &search,
                )
                .map_err(|e| e.to_string())?;
            validate_background_plugins(&effective).map_err(|e| format!("{e:#}"))?;
            if effective.client_settings_changed(
                &self.session_configuration.get_client_configuration(client),
            ) {
                changes.push((*client, effective));
            }
        }
        validate_background_plugins(&staged.with_editor_overrides(&staged.saved_config)?)
            .map_err(|e| format!("{e:#}"))?;
        if misses_plugin {
            notice.push_str("; ");
            notice.push_str(MISSING_PLUGIN);
        }
        Ok(StagedEdit {
            state: staged,
            write,
            changes,
            notice,
        })
    }

    fn apply_configuration_edit(
        &mut self,
        disk: Option<&Disk>,
        edit: Edit,
        cancelled: Option<&std::sync::atomic::AtomicBool>,
        theme_reply: Option<(ClientId, uuid::Uuid, String)>,
    ) -> Result<String, String> {
        if cancelled.is_some_and(|flag| flag.load(Ordering::Acquire)) {
            return Err("Theme selection was cancelled".into());
        }
        let permanent = edit.destination == Destination::Permanent;
        let StagedEdit {
            state: mut staged,
            write,
            mut changes,
            notice,
        } = self.stage_configuration_edit(disk, edit, theme_reply.is_some())?;
        let registry = self.senders.session.clone();
        let commit = || -> Result<(), String> {
            if cancelled.is_some_and(|flag| flag.load(Ordering::Acquire)) {
                return Err("Theme selection was cancelled".into());
            }
            if let Some(write) = write {
                let disk = write.disk;
                Config::try_write_editor_fragment(
                    &disk.overlay,
                    &write.fragment,
                    write.underlay,
                    || {
                        if cancelled.is_some_and(|flag| flag.load(Ordering::Acquire)) {
                            return Err("Theme selection was cancelled".into());
                        }
                        let now = Disk::read(
                            self.config_file_path.as_deref(),
                            self.config_dir.as_deref(),
                            &self.config_search().map_err(|error| format!("{error:#}"))?,
                        )?;
                        if now != *disk {
                            Err("Configuration changed on disk. Reload before saving.".into())
                        } else {
                            Ok(())
                        }
                    },
                )?;
                Self::account_editor_save(&mut staged, self.disk_source().observe());
                for (_, config) in &mut changes {
                    config.plugin_runners.clone_from(&staged.runners);
                }
            }
            staged.refresh_effective_keybinds();
            self.session_configuration = staged;
            Ok(())
        };
        if let Some((client, ..)) = theme_reply {
            registry
                .with_attachment(client, commit)
                .ok_or("Theme selection was cancelled")??;
        } else {
            commit()?;
        }
        // The screen must hold the saved theme's baseline before the preview closes, so
        // closing it keeps that palette instead of the previous one.
        self.publish_runners().map_err(|e| e.to_string())?;
        self.publish_application_theme();
        // Close the preview before reconfiguration can restore its original theme.
        if let Some((client, request, message)) = theme_reply {
            self.senders
                .send_to_screen(ScreenInstruction::PaletteThemeSaved {
                    client,
                    request,
                    result: Ok(message),
                })
                .context("acknowledging theme edit")
                .non_fatal();
        }
        self.propagate_configuration_changes(changes, permanent);
        Ok(notice)
    }
}

#[cfg(test)]
#[path = "unit/configuration_editor.rs"]
mod tests;
