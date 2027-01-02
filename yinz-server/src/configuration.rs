//! Session configuration, live reconfiguration and persistence.
use super::*;
use std::borrow::Cow;
use std::time::Instant;
use yinz_config::config::{
    ConfigWatchDirs, DiskConfigChange, DiskConfigDelivery, DiskConfigObservation,
    MainConfigRevision, ManagedConfigRevision, PluginRunner, PluginRunners,
    ReconfigurationFragment, WriteFailureKind,
};
use yinz_config::editor;
use yinz_config::layout_problems::{LayoutProblem, UnresolvedLayout};
use yinz_config::screen_config::ApplicationThemeConfig;
use yinz_types::cli::{KeyBinding, KeyBindings};
use yinz_types::configuration::{Node, Patch};
use yinz_types::input::native_terminal::TerminalConfig;
use yinz_types::input::options::DEFAULT_LOCKED_ESCAPE_TIMEOUT;
use yinz_types::input::plugins::PluginAliases;
use yinz_types::keys::KeyWithModifier;

#[path = "configuration_editor.rs"]
mod configuration_editor;
pub(crate) use configuration_editor::saves_window_settings;

fn validate_unsaved_native_settings(
    current: &Config,
    requested: &Config,
    saved_terminal: &SavedTerminalReconfigure,
) -> Result<()> {
    let mut changed = saved_terminal
        .saved_changes
        .as_ref()
        .map_err(|error| anyhow!("{error:#}"))?
        .clone();
    if current.terminal.ligatures_enabled() != requested.terminal.ligatures_enabled() {
        changed.push("ligatures/font_ligatures");
    }
    if current.terminal.cell_width_or_default() != requested.terminal.cell_width_or_default() {
        changed.push("cell_width");
    }
    if current.terminal.line_height_or_default() != requested.terminal.line_height_or_default() {
        changed.push("line_height");
    }
    if current.terminal.baseline_offset.unwrap_or(0)
        != requested.terminal.baseline_offset.unwrap_or(0)
    {
        changed.push("baseline_offset");
    }
    if effective_font_features(&current.terminal) != effective_font_features(&requested.terminal) {
        changed.push("font_features");
    }
    changed.extend(changed_padding_settings(
        &current.terminal,
        &requested.terminal,
    ));
    // Native windows read the notch layout only from files, like padding.
    if current.terminal.notch_mode_enabled() != requested.terminal.notch_mode_enabled() {
        changed.push("notch_mode");
    }
    if current.terminal.notch_width != requested.terminal.notch_width {
        changed.push("notch_width");
    }
    if current.terminal.notch_height != requested.terminal.notch_height {
        changed.push("notch_height");
    }
    if current.terminal.tall_tabs_enabled() != requested.terminal.tall_tabs_enabled() {
        changed.push("tall_tabs");
    }
    // Effective values, so omission and an explicit 1 (off) are equivalent.
    if current.terminal.minimum_contrast_ratio() != requested.terminal.minimum_contrast_ratio() {
        changed.push("minimum_contrast");
    }
    // Effective values, so omission equals an explicit 1 / "background".
    if current.terminal.opacity_value() != requested.terminal.opacity_value() {
        changed.push("opacity");
    }
    if current.terminal.opacity_mode_or_default() != requested.terminal.opacity_mode_or_default() {
        changed.push("opacity_mode");
    }
    // Effective values, so omission equals an explicit `blur false`.
    if current.terminal.blur_enabled() != requested.terminal.blur_enabled() {
        changed.push("blur");
    }
    // Effective values, so omission equals a blank path.
    if current.terminal.background_image() != requested.terminal.background_image() {
        changed.push("background_image");
    }
    // The saved comparison covers a directly supplied map. A configuration_edits
    // block can also change the map while staging the fragment.
    let explicit = &saved_terminal.requested.remote_background_images;
    if (explicit.is_none() || *explicit != requested.terminal.remote_background_images)
        && changed_remote_background_images(&current.terminal, &requested.terminal)
        && !changed.contains(&"remote_background_images")
    {
        changed.push("remote_background_images");
    }
    if !changed.is_empty() {
        return Err(anyhow!(
            "changing terminal {} requires a saved configuration: \
             repeat action reconfigure with --write, or edit the session's configuration/drop-in \
             for automatic file reload; the entire fragment was refused",
            changed.join(", ")
        ));
    }
    Ok(())
}

/// An explicit map replaces all overrides. Resolve omitted hosts against the
/// same file default on both sides, even if the session has a different default.
fn changed_remote_background_images(current: &TerminalConfig, requested: &TerminalConfig) -> bool {
    let before = &current.remote_background_images;
    let after = &requested.remote_background_images;
    before != after
        && before
            .iter()
            .chain(after)
            .flat_map(|images| images.keys())
            .any(|host| {
                let next = if after
                    .as_ref()
                    .is_some_and(|images| images.contains_key(host))
                {
                    requested.background_image_for(Some(host))
                } else {
                    current.background_image()
                };
                current.background_image_for(Some(host)) != next
            })
}

/// Names the padding keys behind a change in effective padding or padding
/// colour. Native windows read padding only from files, so an unsaved change
/// would be a silent no-op.
/// A changed side is named by its own key when that key differs, otherwise by
/// the `padding` shorthand that produced it.
fn changed_padding_settings(
    current: &TerminalConfig,
    requested: &TerminalConfig,
) -> Vec<&'static str> {
    let (before, after) = (current.padding_sides(), requested.padding_sides());
    let sides = [
        (
            "padding_top",
            before.top != after.top,
            current.padding_top != requested.padding_top,
        ),
        (
            "padding_right",
            before.right != after.right,
            current.padding_right != requested.padding_right,
        ),
        (
            "padding_bottom",
            before.bottom != after.bottom,
            current.padding_bottom != requested.padding_bottom,
        ),
        (
            "padding_left",
            before.left != after.left,
            current.padding_left != requested.padding_left,
        ),
    ];
    let mut changed = Vec::new();
    if sides
        .iter()
        .any(|&(_, effective, explicit)| effective && !explicit)
    {
        changed.push("padding");
    }
    changed.extend(
        sides
            .iter()
            .filter(|&&(_, effective, explicit)| effective && explicit)
            .map(|&(name, ..)| name),
    );
    if current.padding_balance_enabled() != requested.padding_balance_enabled() {
        changed.push("padding_balance");
    }
    if current.padding_color_mode() != requested.padding_color_mode() {
        changed.push("padding_color");
    }
    changed
}

fn changed_saved_terminal_settings(
    requested: &TerminalConfig,
    current: &TerminalConfig,
) -> impl Iterator<Item = &'static str> {
    let cursor_trail = requested
        .cursor_trail
        .filter(|value| *value != current.cursor_trail_enabled())
        .map(|_| "cursor_trail");
    let cursor_unfocused_hollow = requested
        .cursor_unfocused_hollow
        .filter(|value| *value != current.cursor_unfocused_hollow_enabled())
        .map(|_| "cursor_unfocused_hollow");
    let smooth_scrolling = requested
        .smooth_scrolling
        .filter(|value| *value != current.smooth_scrolling_enabled())
        .map(|_| "smooth_scrolling");
    let button_depth = requested
        .button_depth
        .filter(|_| requested.button_relief() != current.button_relief())
        .map(|_| "button_depth");
    let button_pressed_depth = requested
        .button_pressed_depth
        .filter(|_| requested.pressed_button_relief() != current.pressed_button_relief())
        .map(|_| "button_pressed_depth");
    let button_edge = requested
        .button_edge
        .filter(|value| *value != current.button_edge_or_default())
        .map(|_| "button_edge");
    let scroll_animation_duration = requested
        .scroll_animation_duration
        .filter(|value| *value != current.scroll_animation_duration_ms())
        .map(|_| "scroll_animation_duration");
    let scroll_momentum = requested
        .scroll_momentum
        .filter(|value| *value != current.scroll_momentum_enabled())
        .map(|_| "scroll_momentum");
    let scroll_momentum_friction = requested
        .scroll_momentum_friction
        .filter(|value| *value != current.scroll_momentum_friction_or_default())
        .map(|_| "scroll_momentum_friction");
    let bookmark_swipe = requested
        .bookmark_swipe
        .filter(|value| *value != current.bookmark_swipe_enabled())
        .map(|_| "bookmark_swipe");
    let bookmark_swipe_duration = requested
        .bookmark_swipe_duration
        .filter(|value| *value != current.bookmark_swipe_duration_ms())
        .map(|_| "bookmark_swipe_duration");
    [
        (
            "underline_offset",
            requested.underline_offset,
            current.underline_offset,
        ),
        (
            "underline_thickness",
            requested.underline_thickness,
            current.underline_thickness,
        ),
    ]
    .into_iter()
    .filter_map(|(name, requested, current)| {
        requested
            .filter(|value| *value != current.unwrap_or(0))
            .map(|_| name)
    })
    .chain(cursor_trail)
    .chain(cursor_unfocused_hollow)
    .chain(smooth_scrolling)
    .chain(scroll_animation_duration)
    .chain(scroll_momentum)
    .chain(scroll_momentum_friction)
    .chain(bookmark_swipe)
    .chain(bookmark_swipe_duration)
    .chain(button_depth)
    .chain(button_pressed_depth)
    .chain(button_edge)
    .chain(changed_button_fonts(requested, current))
    .chain(
        (requested.remote_background_images.is_some()
            && changed_remote_background_images(current, requested))
        .then_some("remote_background_images"),
    )
}

/// The requested button and title font settings whose effect differs from the saved ones.
fn changed_button_fonts(
    requested: &TerminalConfig,
    current: &TerminalConfig,
) -> impl Iterator<Item = &'static str> {
    let (button, saved_button) = (requested.button_font(), current.button_font());
    let (title, saved_title) = (requested.title_font(), current.title_font());
    // A label without a size of its own has the terminal's.
    let resized = |requested: Option<f32>, saved: Option<f32>| {
        requested.is_some_and(|size| size != saved.unwrap_or(current.font_size_points()))
    };
    [
        (
            "button_font",
            requested.button_font.is_some() && button.family != saved_button.family,
        ),
        (
            "button_font_weight",
            requested.button_font_weight.is_some() && button.weight != saved_button.weight,
        ),
        (
            "button_font_italic",
            requested.button_font_italic.is_some() && button.italic != saved_button.italic,
        ),
        (
            "button_font_size",
            resized(requested.button_font_size, saved_button.size),
        ),
        (
            "title_font",
            requested.title_font.is_some() && title.family != saved_title.family,
        ),
        (
            "title_font_weight",
            requested.title_font_weight.is_some() && title.weight != saved_title.weight,
        ),
        (
            "title_font_italic",
            requested.title_font_italic.is_some() && title.italic != saved_title.italic,
        ),
        (
            "title_font_size",
            resized(requested.title_font_size, saved_title.size),
        ),
    ]
    .into_iter()
    .filter_map(|(name, changed)| changed.then_some(name))
}

struct SavedTerminalReconfigure {
    requested: TerminalConfig,
    saved_changes: Result<Vec<&'static str>>,
}

impl SavedTerminalReconfigure {
    fn read(config: &str, session_data: &Arc<RwLock<Option<SessionMetaData>>>) -> Result<Self> {
        let requested = Config::terminal_settings_from_kdl(config)
            .map_err(|error| anyhow!(yinz_config::editor::validation_error(error)))?
            .unwrap_or_default();
        let names = [
            requested.underline_offset.map(|_| "underline_offset"),
            requested.underline_thickness.map(|_| "underline_thickness"),
            requested.cursor_trail.map(|_| "cursor_trail"),
            requested
                .cursor_unfocused_hollow
                .map(|_| "cursor_unfocused_hollow"),
            requested.smooth_scrolling.map(|_| "smooth_scrolling"),
            requested
                .scroll_animation_duration
                .map(|_| "scroll_animation_duration"),
            requested.scroll_momentum.map(|_| "scroll_momentum"),
            requested
                .scroll_momentum_friction
                .map(|_| "scroll_momentum_friction"),
            requested.bookmark_swipe.map(|_| "bookmark_swipe"),
            requested
                .bookmark_swipe_duration
                .map(|_| "bookmark_swipe_duration"),
            requested.button_depth.map(|_| "button_depth"),
            requested
                .button_pressed_depth
                .map(|_| "button_pressed_depth"),
            requested.button_edge.map(|_| "button_edge"),
            requested.button_font.as_ref().map(|_| "button_font"),
            requested.button_font_weight.map(|_| "button_font_weight"),
            requested.button_font_italic.map(|_| "button_font_italic"),
            requested.button_font_size.map(|_| "button_font_size"),
            requested.title_font.as_ref().map(|_| "title_font"),
            requested.title_font_weight.map(|_| "title_font_weight"),
            requested.title_font_italic.map(|_| "title_font_italic"),
            requested.title_font_size.map(|_| "title_font_size"),
            requested
                .remote_background_images
                .as_ref()
                .map(|_| "remote_background_images"),
        ];
        let saved_changes = if names.iter().any(Option::is_some) {
            let (file, dir, search) = with_session(session_data, |session| {
                (
                    session.config_file_path.clone(),
                    session.config_dir.clone(),
                    session.config_search(),
                )
            })?
            .context("session is unavailable")?;
            Config::load_saved(file.as_deref(), dir.as_deref(), &search?)
                .map(|saved| changed_saved_terminal_settings(&requested, &saved.terminal).collect())
                .map_err(|error| anyhow!(error.diagnostic_message()))
                .with_context(|| format!(
                    "cannot compare terminal {} with the saved configuration; the entire fragment was refused. \
                     Repair or restore the reported file for automatic reload. \
                     Use --write to attempt to save the fragment in the session's managed drop-in",
                    names.into_iter().flatten().collect::<Vec<_>>().join(", ")
                ))
        } else {
            Ok(vec![])
        };
        Ok(Self {
            requested,
            saved_changes,
        })
    }

    fn defer_save(&self, current: &TerminalConfig) -> bool {
        !self.saved_changes.as_ref().is_ok_and(Vec::is_empty)
            || changed_saved_terminal_settings(&self.requested, current)
                .next()
                .is_some()
    }
}

fn inspect_reconfiguration(fragment: &str, write: bool) -> Result<ReconfigurationFragment> {
    let inspected = Config::inspect_reconfiguration(fragment)
        .map_err(|error| anyhow!(yinz_config::editor::validation_error(error)))?;
    let explicit: Vec<_> = ["initial_columns", "initial_rows"]
        .into_iter()
        .zip(inspected.axes)
        .filter_map(|(name, value)| value.map(|_| name))
        .collect();
    anyhow::ensure!(
        write || explicit.is_empty(),
        "setting terminal {} requires a saved configuration: repeat action reconfigure with --write, or edit the host configuration/drop-in; the entire fragment was refused",
        explicit.join(", ")
    );
    Ok(inspected)
}

/// The feature list as the shaper sees it: omission and an empty list both mean
/// none, and `calt` equals `+calt`. Order stays significant.
fn effective_font_features(
    terminal: &yinz_types::input::native_terminal::TerminalConfig,
) -> Vec<std::result::Result<([u8; 4], u16), &str>> {
    terminal
        .font_features
        .iter()
        .flatten()
        .map(|text| {
            yinz_types::input::native_terminal::parse_font_feature(text).ok_or(text.as_str())
        })
        .collect()
}

fn validate_background_plugins(
    config: &Config,
    config_dir: Option<&Path>,
    search: &yinz_runtime::ConfigSearch,
    site: Option<&Path>,
) -> Result<()> {
    let site = site.filter(|_| config.options.user_plugin_dir.is_none());
    let user = search.user_plugin_dir_or_default(
        config.options.user_plugin_dir.clone(),
        config_dir.map(Path::to_owned),
    );
    for declaration in &config.background_plugins {
        let mut declaration = declaration.clone();
        declaration.populate_run_plugin_if_needed(&config.plugins);
        let run = declaration
            .get_run_plugin()
            .with_context(|| format!("unknown load_plugins alias: {declaration:?}"))?;
        yinz_config::plugins::PluginConfig::select_in(
            &run,
            [user.as_deref(), site].into_iter().flatten(),
        )
        .with_context(|| format!("Failed to resolve plugin: {}", run.location))?;
    }
    Ok(())
}

#[derive(Debug, Clone)]
struct BackgroundPluginConfiguration {
    declarations: std::collections::BTreeSet<RunPluginOrAlias>,
    cleared: bool,
    aliases: PluginAliases,
}

impl BackgroundPluginConfiguration {
    fn from_config(config: &Config) -> Self {
        let aliases = config
            .background_plugins
            .iter()
            .filter_map(|declaration| match declaration {
                RunPluginOrAlias::Alias(alias) => config
                    .plugins
                    .aliases
                    .get(&alias.name)
                    .map(|plugin| (alias.name.clone(), plugin.clone())),
                RunPluginOrAlias::RunPlugin(_) => None,
            })
            .collect();
        Self {
            declarations: config.background_plugins.clone(),
            cleared: config.background_plugins_cleared,
            aliases: PluginAliases::from_data(aliases),
        }
    }
}

/// A later runtime edit supersedes only the live part of an unconfirmed save.
#[derive(Debug, Clone)]
struct PendingRunnerSave {
    written: PluginRunner,
    superseded: bool,
}

struct ClientLayoutProblems {
    bindings: Vec<UnresolvedLayout>,
    // Fragments resolve against the base before session editor overrides are applied.
    fragment_dir: Option<PathBuf>,
    // Only actions without their own lookup directory need this fallback.
    effective_dir: Option<PathBuf>,
}

type UnresolvedByClient = BTreeMap<ClientId, ClientLayoutProblems>;

#[derive(Debug, Clone, Default)]
pub(crate) struct SessionConfiguration {
    /// Fallback for plugin workers when the first opening read site layers and saves per user.
    pub(super) site_plugin_dir: Option<PathBuf>,
    runners: PluginRunners,
    enqueued_runners: PluginRunners,
    disk_dirs: Option<ConfigWatchDirs>,
    // Watcher reads begun before a successful save may still be in the server queue.
    last_disk_check: Option<Instant>,
    // Main file used to compose the last confirmed runner table.
    runner_main: Option<MainConfigRevision>,
    // Only settings already accounted for by a save or a watcher delivery.
    disk_view: Option<Config>,
    // A save can confirm runners before the first complete settings reload.
    runner_only_baseline: Option<PluginRunners>,
    // Successfully written names awaiting a complete read of the winning layers.
    pending_runner_saves: HashMap<String, PendingRunnerSave>,
    runner_echo: bool,
    #[cfg(test)]
    matched_echoes: usize,
    pending_editor_reload: Option<Config>,
    startup_axes_save: Option<ManagedConfigRevision>,
    editor_overrides: Vec<yinz_types::configuration::Patch>,
    /// The first reading of `editor_overrides`. Applying them again must not look a second time
    /// at the layouts that their actions name.
    override_source: Option<Config>,
    editor_effective: HashMap<ClientId, Config>,
    runtime_config: HashMap<ClientId, Config>, // if present, overrides the saved_config
    detached_runtime_config: Option<Config>,
    // The threads apply shared defaults from the last reconfigure, even if
    // that client later disconnects or is absent from the next batch.
    thread_config: Arc<Config>,
    // Without plugin defaults the editor's bindings are already effective.
    effective_keybinds: HashMap<ClientId, Keybinds>,
    plugin_default_keybinds: BTreeMap<PluginId, Keybinds>,
    background_plugins: Option<BackgroundPluginConfiguration>,
    /// The session's own theme definition, which shared application color answers and the
    /// pane palette resolve from (`docs/TERMINAL_COLORS.md`). It changes only on
    /// session-wide paths: disk reloads, saved or session-wide fragments and editor edits.
    /// One client's attach options or unsaved per-client reconfigure never reach it.
    /// `None` follows `saved_config` until something changes either of them.
    application_theme_source: Option<Arc<Config>>,
    /// The application theme the screen holds. `None` until the session is initialized.
    published_application_theme: Option<ApplicationThemeConfig>,
    pub(super) saved_config: Config, // the config as it is on disk (not guaranteed),
                                     // when changed, this resets the runtime config to
                                     // be identical to it and override any previous
                                     // changes
}

/// A bound action that a plugin receives without all of its fields.
struct ReceivedAction<'a> {
    /// Read from the saved configuration instead of what the client binds.
    saved: bool,
    /// The request takes the action off its key.
    gone: bool,
    slot: (InputMode, &'a KeyWithModifier),
    index: usize,
    form: serde_json::Value,
    action: Action,
}

impl ReceivedAction<'_> {
    /// The full action that a plugin means by `sent`, its action number `index` for `slot`.
    /// Overrides that name different layouts look the same to a plugin when their contents are.
    /// `None` if `sent` can stand for several of those. It is then bound as sent, and cannot be
    /// saved with a layout that the user did not choose for it.
    fn find<'a>(
        received: &'a [Self],
        sent: &serde_json::Value,
        slot: (InputMode, &KeyWithModifier),
        index: usize,
    ) -> Option<&'a Action> {
        // A plugin sees what the client binds. It can leave an action on its key, move it or
        // copy it.
        let rank = |it: &Self| (it.saved, it.slot != slot, !it.gone);
        let matching = || received.iter().filter(|it| it.form == *sent);
        let best = matching().map(rank).min()?;
        let candidates: Vec<_> = matching().filter(|it| rank(it) == best).collect();
        fn source<'a>(
            it: &'a ReceivedAction<'_>,
        ) -> Option<&'a yinz_types::input::actions::LayoutSource> {
            match &it.action {
                Action::OverrideLayout { layout_source, .. } => layout_source.as_ref(),
                _ => None,
            }
        }
        let first = *candidates.first()?;
        let found = if candidates.iter().all(|it| source(it) == source(first)) {
            Some(first)
        } else if candidates.iter().all(|it| it.slot == first.slot) {
            candidates.into_iter().find(|it| it.index == index)
        } else {
            None
        };
        found.map(|it| &it.action)
    }
}

impl SessionConfiguration {
    pub(super) fn initialize_config(
        &mut self,
        config: Config,
        dirs: ConfigWatchDirs,
        path: Option<&Path>,
    ) -> Option<DiskConfigObservation> {
        let seed = dirs
            .observe(path)
            .map_err(|e| anyhow!("{}", e.diagnostic_message()))
            .context("observing initial configuration")
            .to_log()
            .ok();
        self.set_saved_configuration(config);
        self.runner_main = seed.as_ref().map(|view| view.main_revision.clone());
        self.set_disk_view(seed.as_ref().map(|view| view.resolved.clone()));
        self.disk_dirs = Some(dirs);
        seed
    }

    /// The bindings of each client that have no layout, with the folder for its layouts. Without
    /// clients, those of the settings that the session keeps for the next one.
    fn unresolved_layouts(&self) -> UnresolvedByClient {
        let session_dir = self.layout_dir();
        let dir = |config: &Config| {
            config
                .options
                .layout_dir
                .clone()
                .or_else(|| session_dir.clone())
        };
        let of = |config: &Config, base: &Config| ClientLayoutProblems {
            bindings: config.unresolved_layouts(),
            fragment_dir: dir(base),
            effective_dir: dir(config),
        };
        if self.runtime_config.is_empty() {
            let detached = self.get_client_configuration(&ClientId::NONE);
            let base = self
                .detached_runtime_config
                .as_ref()
                .unwrap_or(&self.saved_config);
            return BTreeMap::from([(ClientId::NONE, of(&detached, base))]);
        }
        self.runtime_config
            .iter()
            .map(|(client, base)| match self.editor_effective.get(client) {
                Some(config) => (*client, of(config, base)),
                None => (*client, of(&self.get_client_configuration(client), base)),
            })
            .collect()
    }

    /// The folder in which the bindings of `client` find layouts by name.
    pub(super) fn client_layout_dir(&self, client: &ClientId) -> Option<PathBuf> {
        let configured = self.get_client_configuration(client).options.layout_dir;
        configured.or_else(|| self.layout_dir())
    }

    /// The folder in which the session's configuration finds layouts by name.
    pub(crate) fn layout_dir(&self) -> Option<PathBuf> {
        self.disk_dirs
            .as_ref()
            .and_then(ConfigWatchDirs::layout_dir)
    }

    fn set_disk_view(&mut self, view: Option<Config>) {
        self.disk_view = view;
        self.runner_only_baseline = None;
    }

    fn install_runners(&mut self, runners: PluginRunners) {
        self.runners = runners;
        for config in self.editor_effective.values_mut() {
            config.plugin_runners.clone_from(&self.runners);
        }
    }

    fn confirmed_disk_runners(&self) -> Option<&PluginRunners> {
        self.disk_view
            .as_ref()
            .map(|view| &view.plugin_runners)
            .or(self.runner_only_baseline.as_ref())
    }

    fn reconcile_disk_runners(&mut self, disk: &PluginRunners, live: &mut PluginRunners) {
        let saved = std::mem::take(&mut self.pending_runner_saves);
        let independently_changed = self.confirmed_disk_runners().is_none_or(|old| {
            old.keys().chain(disk.keys()).any(|name| {
                let observed = disk.get(name);
                // After a runtime edit, only the last confirmed winner and the
                // provisional write are echoes. A third value or removal is new.
                old.get(name) != observed
                    && saved.get(name).is_none_or(|pending| {
                        pending.superseded && observed != Some(&pending.written)
                    })
            })
        });
        if independently_changed {
            live.clone_from(disk);
        } else {
            // A later layer can shadow a save, leaving the disk value unchanged.
            // Reconcile just those names so unrelated runtime overrides survive.
            for (name, pending) in saved {
                if pending.superseded {
                    continue;
                }
                if let Some(value) = disk.get(&name) {
                    live.insert(name, value.clone());
                } else {
                    live.remove(&name);
                }
            }
        }
        if let Some(view) = &mut self.disk_view {
            view.plugin_runners.clone_from(disk);
        } else {
            self.runner_only_baseline = Some(disk.clone());
        }
    }

    fn account_disk_runners(&mut self, disk: &PluginRunners) {
        let mut live = self.runners.clone();
        self.reconcile_disk_runners(disk, &mut live);
        self.install_runners(live);
        self.saved_config.plugin_runners.clone_from(disk);
    }

    fn normalized_disk_settings(old: &Config, next: &Config) -> Config {
        let mut old = old.clone();
        old.terminal.initial_columns = next.terminal.initial_columns;
        old.terminal.initial_rows = next.terminal.initial_rows;
        old.plugin_runners.clone_from(&next.plugin_runners);
        old
    }

    fn same_disk_settings(old: &Config, next: &Config) -> bool {
        Self::normalized_disk_settings(old, next).same_settings(next)
    }

    fn runner_projection(&self, config: &Config) -> bool {
        self.disk_view.as_ref().is_some_and(|old| {
            Self::same_disk_settings(old, config)
                && (self.runner_echo || old.plugin_runners != config.plugin_runners)
        })
    }

    /// Replace the saved config. This never changes the session theme source: on the
    /// `--write` path `new_saved_config` is one client's effective config, attach options
    /// included. A disk reload goes through [`Self::reload_saved_config`].
    pub fn change_saved_config(&mut self, new_saved_config: Config) -> Vec<(ClientId, Config)> {
        // Direct saved-config callers can supply the file view before layout
        // and theme resolution. Watcher echoes use the resolved view instead.
        if let Some(expected) = &self.pending_editor_reload
            && (expected.same_settings(&new_saved_config)
                || self.saved_config.same_settings(&new_saved_config))
        {
            return vec![];
        }
        let before: Vec<_> = self
            .runtime_config
            .keys()
            .map(|id| (*id, self.get_client_configuration(id)))
            .collect();
        self.runners.clone_from(&new_saved_config.plugin_runners);
        self.runner_echo = false;
        self.materialize_application_theme_source();
        self.pending_editor_reload = None;
        self.background_plugins = Some(BackgroundPluginConfiguration::from_config(
            &new_saved_config,
        ));
        let previous_saved_config =
            std::mem::replace(&mut self.saved_config, new_saved_config.clone());
        let had_detached_runtime = self.detached_runtime_config.take().is_some();
        self.read_editor_overrides()
            .map_err(|error| anyhow!("{error}"))
            .context("reading the session's configuration overrides again")
            .non_fatal();

        let mut config_changes = vec![];
        for (client_id, previous) in before {
            self.runtime_config
                .insert(client_id, new_saved_config.clone());
            let next = self.apply_editor_overrides(new_saved_config.clone());
            if previous.client_settings_changed(&next) {
                config_changes.push((client_id, next));
            }
        }
        // The last departing client's baseline may differ from the threads' current state.
        if self.runtime_config.is_empty()
            && (had_detached_runtime
                || previous_saved_config.client_settings_changed(&new_saved_config))
        {
            config_changes.push((
                ClientId::NONE,
                self.apply_editor_overrides(new_saved_config),
            ));
        }
        self.recompute_effective_keybinds();
        config_changes
    }

    /// Keep each client's reconciled settings and use the disk view for future saves.
    fn commit_mixed_save(
        &mut self,
        saved: Config,
        candidate: Config,
        clients: HashMap<ClientId, Config>,
    ) -> Vec<(ClientId, Config)> {
        let before: Vec<_> = self
            .runtime_config
            .keys()
            .map(|id| (*id, self.get_client_configuration(id)))
            .collect();
        self.saved_config = saved;
        self.background_plugins = Some(BackgroundPluginConfiguration::from_config(&candidate));
        self.runners = candidate.plugin_runners;
        self.runtime_config = clients;
        self.recompute_effective_keybinds();
        before
            .into_iter()
            .filter_map(|(id, previous)| {
                let next = self.get_client_configuration(&id);
                previous
                    .client_settings_changed(&next)
                    .then_some((id, next))
            })
            .collect()
    }

    /// The config file changed on disk. Unless this is the echo of a write the session
    /// already applied (an editor or keybinding save), the disk config becomes the session
    /// theme source.
    pub fn reload_saved_config(&mut self, config: Config) -> Vec<(ClientId, Config)> {
        let echo = self
            .pending_editor_reload
            .as_ref()
            .is_some_and(|expected| Self::same_disk_settings(expected, &config));
        if echo || self.runner_projection(&config) {
            #[cfg(test)]
            if echo {
                self.matched_echoes += 1;
            }
            self.account_disk_runners(&config.plugin_runners);
            if let Some(expected) = self.pending_editor_reload.as_mut().filter(|_| echo) {
                expected.plugin_runners.clone_from(&config.plugin_runners);
            }
            self.runner_echo = true;
            self.set_disk_view(Some(config));
            return vec![];
        }
        // This is a real non-echo disk change, even if the result happens
        // to equal the saved configuration before layout resolution.
        self.pending_editor_reload = None;
        self.pending_runner_saves.clear();
        self.set_disk_view(Some(config.clone()));
        self.set_application_theme_source(config.clone());
        self.change_saved_config(config)
    }
    pub fn set_saved_configuration(&mut self, config: Config) {
        self.runners = config.plugin_runners.clone();
        self.enqueued_runners = self.runners.clone();
        self.background_plugins = Some(BackgroundPluginConfiguration::from_config(&config));
        self.saved_config = config;
        self.detached_runtime_config = None;
        self.recompute_effective_keybinds();
        self.initialize_application_theme(self.saved_config.clone());
    }
    /// The creating client's merged config supplies both the initial thread
    /// defaults and the independent application theme. Nothing is sent here.
    pub fn initialize_application_theme(&mut self, source: Config) {
        self.thread_config = Arc::new(source);
        self.application_theme_source = Some(self.thread_config.clone());
        self.published_application_theme = Some(self.application_theme_configuration());
    }
    fn application_theme_source(&self) -> &Config {
        self.application_theme_source
            .as_deref()
            .unwrap_or(&self.saved_config)
    }
    /// Pin the source before `saved_config` changes on a path that must not move it.
    fn materialize_application_theme_source(&mut self) {
        if self.application_theme_source.is_none() {
            self.set_application_theme_source(self.saved_config.clone());
        }
    }
    /// The session theme the screen resolves shared application answers from.
    pub fn application_theme_configuration(&self) -> ApplicationThemeConfig {
        ApplicationThemeConfig::from_config(
            &self.apply_editor_overrides(self.application_theme_source().clone()),
        )
    }
    /// The session theme source with a session-wide KDL `fragment` applied. The fragment
    /// is the whole user change, so its actions name layouts in the session's layout dir,
    /// as in [`Self::reconfigure_runtime_config`]. A parse failure reports the same
    /// actionable reason as the runtime reconfigure.
    fn application_theme_source_with(
        &self,
        fragment: &str,
        config_dir: Option<&Path>,
        search: &yinz_runtime::ConfigSearch,
    ) -> Result<Config> {
        let layout_dir = yinz_config::config::session_layout_dir(config_dir, search);
        Config::from_kdl_in(
            fragment,
            Some(self.application_theme_source().clone()),
            layout_dir.as_deref(),
        )
        .map_err(|error| anyhow!(yinz_config::editor::validation_error(error)))
    }
    fn set_application_theme_source(&mut self, source: Config) {
        self.application_theme_source = Some(Arc::new(source));
    }
    /// Record the application theme the screen must hold now, returning it when it
    /// changed. An uninitialized session records it silently: its screen resolved the
    /// same value from the startup config.
    fn take_application_theme_change(&mut self) -> Option<ApplicationThemeConfig> {
        let current = self.application_theme_configuration();
        let changed = self
            .published_application_theme
            .as_ref()
            .is_some_and(|published| *published != current);
        if self.published_application_theme.as_ref() != Some(&current) {
            self.published_application_theme = Some(current.clone());
        }
        changed.then_some(current)
    }
    pub fn set_client_runtime_configuration(
        &mut self,
        client_id: ClientId,
        mut client_config: Config,
    ) {
        if let Some(background) = &self.background_plugins {
            client_config
                .prepare_attachment_tabs(&background.aliases)
                .map_err(|error| anyhow!("{error}"))
                .context("resolving overlay tabs for attachment")
                .non_fatal();
        }
        self.detached_runtime_config = None;
        self.runtime_config.insert(client_id, client_config);
        self.recompute_effective_keybinds();
    }
    /// Retain the last client's runtime baseline as session state, without its client identity.
    pub fn remove_client(&mut self, client_id: ClientId) {
        let departed = self.runtime_config.remove(&client_id);
        if self.runtime_config.is_empty() && departed.is_some() {
            self.detached_runtime_config = departed;
        }
        self.editor_effective.remove(&client_id);
        self.effective_keybinds.remove(&client_id);
    }
    pub fn get_client_keybinds(&self, client_id: &ClientId) -> &Keybinds {
        if self.has_client(client_id)
            && let Some(config) = self.editor_effective.get(client_id)
        {
            return self
                .effective_keybinds
                .get(client_id)
                .unwrap_or(&config.keybinds);
        }
        self.detached_runtime_config
            .as_ref()
            .filter(|_| *client_id == ClientId::NONE)
            .map(|config| &config.keybinds)
            .unwrap_or(&self.saved_config.keybinds)
    }
    pub fn get_client_default_input_mode(&self, client_id: &ClientId) -> InputMode {
        self.editor_effective
            .get(client_id)
            .map(|config| config.options.default_mode)
            .unwrap_or_else(|| {
                self.get_client_configuration(client_id)
                    .options
                    .default_mode
            })
            .unwrap_or_default()
    }
    pub fn get_client_locked_escape_timeout(&self, client_id: &ClientId) -> Duration {
        let millis = self
            .editor_effective
            .get(client_id)
            .map(|config| config.options.locked_escape_timeout_ms)
            .unwrap_or_else(|| {
                self.get_client_configuration(client_id)
                    .options
                    .locked_escape_timeout_ms
            })
            .unwrap_or(DEFAULT_LOCKED_ESCAPE_TIMEOUT);
        Duration::from_millis(millis.get())
    }
    pub fn get_client_configuration(&self, client_id: &ClientId) -> Config {
        if let Some(config) = self.editor_effective.get(client_id) {
            return config.clone();
        }
        self.apply_editor_overrides(self.base_client_configuration(client_id))
    }
    fn base_client_configuration(&self, client_id: &ClientId) -> Config {
        let mut config = self
            .runtime_config
            .get(client_id)
            .or_else(|| {
                self.detached_runtime_config
                    .as_ref()
                    .filter(|_| *client_id == ClientId::NONE)
            })
            .unwrap_or(&self.saved_config)
            .clone();
        config.plugin_runners.clone_from(&self.runners);
        if let Some(background) = &self.background_plugins {
            config.background_plugins = background.declarations.clone();
            config.background_plugins_cleared = background.cleared;
            config.plugins.merge(background.aliases.clone());
        }
        config
    }

    /// A targeted edit can change background aliases for clients whose own
    /// fragments were never parsed. Check the bases used by the next edit as
    /// well as the views with editor overrides before installing the stage.
    fn validate_shared_tabs(&mut self, previous: &Self) -> Result<()> {
        if self.background_plugins.as_ref().map(|bg| &bg.aliases)
            == previous.background_plugins.as_ref().map(|bg| &bg.aliases)
        {
            return Ok(());
        }
        let clients: Vec<_> = self.runtime_config.keys().copied().collect();
        for id in clients {
            let mut base = self.base_client_configuration(&id);
            base.resolved_overlay_tab_plugins()
                .map_err(|error| anyhow!("{error}"))
                .with_context(|| format!("checking overlay tabs for client {id}"))?;
            base.discard_obsolete_attachment_tabs();
            if let Some(live) = self.runtime_config.get_mut(&id) {
                live.overlay_tab_fallback
                    .clone_from(&base.overlay_tab_fallback);
            }
            let effective = if self.editor_overrides.is_empty() {
                base
            } else {
                self.with_editor_overrides(&base)
                    .map_err(|error| anyhow!("{error}"))
                    .with_context(|| format!("checking overlay overrides for client {id}"))?
            };
            self.editor_effective.insert(id, effective);
        }
        Ok(())
    }
    pub fn reconfigure_runtime_config(
        &mut self,
        client_id: &ClientId,
        stringified_config: String,
        config_file_path: Option<&Path>,
        config_dir: Option<&Path>,
        search: &yinz_runtime::ConfigSearch,
    ) -> Result<(Option<Config>, bool)> {
        let current = self.get_client_configuration(client_id);
        let base = self.base_client_configuration(client_id);
        editor::refuse_held_fragment(&base, &stringified_config).map_err(|e| anyhow!("{e}"))?;
        // The fragment's actions name layouts as the session's config does.
        let layout_dir = yinz_config::config::session_layout_dir(config_dir, search);
        let new_config =
            Config::from_kdl_in(&stringified_config, Some(base), layout_dir.as_deref())
                .and_then(|config| {
                    config.resolve_plugin_repositories(config_file_path, config_dir, search)
                })
                .map_err(|error| anyhow!(yinz_config::editor::validation_error(error)))?;
        validate_background_plugins(
            &new_config,
            config_dir,
            search,
            self.site_plugin_dir.as_deref(),
        )?;
        let (definitions, only) =
            Config::runner_fragment(&stringified_config).map_err(|e| anyhow!("{e}"))?;
        for name in definitions.keys() {
            if let Some(pending) = self.pending_runner_saves.get_mut(name) {
                pending.superseded = true;
            }
        }
        self.install_runners(new_config.plugin_runners.clone());
        if only {
            return Ok((Some(self.get_client_configuration(client_id)), false));
        }
        self.background_plugins = Some(BackgroundPluginConfiguration::from_config(&new_config));
        self.runtime_config.insert(*client_id, new_config.clone());
        self.recompute_effective_keybinds();
        let effective = self.get_client_configuration(client_id);
        let changed = current.client_settings_changed(&effective);
        self.forget_transient(client_id);
        Ok((Some(effective), changed))
    }

    /// Put back what a plugin did not receive of the actions that it binds. An event leaves out
    /// the swap layouts that JSON cannot carry and where a loaded override came from, so a binding
    /// moved to another key would lose them.
    /// Call this before the keys in `unbound` are cleared.
    fn restore_received_actions(
        &self,
        client_id: &ClientId,
        rebound: &mut [(InputMode, KeyWithModifier, Vec<Action>)],
        unbound: &[(InputMode, KeyWithModifier)],
    ) {
        let live = self.with_plugin_defaults(self.get_client_configuration(client_id));
        let sent_forms: Vec<Vec<_>> = rebound
            .iter()
            .map(|(_, _, actions)| {
                let form = |action| serde_json::to_value(action).ok();
                actions.iter().map(form).collect()
            })
            .collect();
        let slots = [(false, &live.keybinds), (true, &self.saved_config.keybinds)]
            .into_iter()
            .flat_map(|(saved, keybinds)| keybinds.0.iter().map(move |mode| (saved, mode)))
            .flat_map(|(saved, (mode, keys))| {
                keys.iter()
                    .map(move |(key, actions)| (saved, mode, key, actions))
            });
        let mut incomplete: Vec<_> = slots
            .flat_map(|(saved, mode, key, actions)| {
                actions
                    .iter()
                    .enumerate()
                    .map(move |(index, action)| (saved, mode, key, index, action))
            })
            .filter_map(|(saved, mode, key, index, action)| {
                let received = match action.for_plugin_event() {
                    // `NoOp` stands for any action that JSON refuses, so it does not tell which.
                    Cow::Owned(Action::NoOp) => return None,
                    Cow::Owned(received) => received,
                    Cow::Borrowed(Action::OverrideLayout { tabs, .. }) if !tabs.is_empty() => {
                        action.clone()
                    },
                    Cow::Borrowed(_) => return None,
                };
                let form = serde_json::to_value(received).ok()?;
                let replaced_by = rebound
                    .iter()
                    .zip(&sent_forms)
                    .find(|(slot, _)| (&slot.0, &slot.1) == (mode, key));
                let gone = match replaced_by {
                    Some((_, forms)) => !forms.iter().flatten().any(|sent| *sent == form),
                    None => unbound.iter().any(|slot| (&slot.0, &slot.1) == (mode, key)),
                };
                Some(ReceivedAction {
                    saved,
                    gone,
                    slot: (*mode, key),
                    index,
                    form,
                    action: action.clone(),
                })
            })
            .collect();
        incomplete.sort_by(|a, b| (a.saved, a.slot, a.index).cmp(&(b.saved, b.slot, b.index)));
        for (mode, key, actions) in rebound {
            let same = live.keybinds.get_actions_for_key_in_mode(mode, key);
            let moved = unbound
                .iter()
                .filter_map(|(mode, key)| live.keybinds.get_actions_for_key_in_mode(mode, key));
            // A bare override can be intentional. Recover missing fields only from the
            // same live key or a key explicitly removed in this request.
            let sources = same.into_iter().chain(moved).flatten();
            for (index, action) in actions.iter_mut().enumerate() {
                let Ok(sent) = serde_json::to_value(&*action) else {
                    continue;
                };
                if let Some(source) = sources.clone().find(|source| {
                    source.unresolved_layout().is_some()
                        && (serde_json::to_value(source).is_ok_and(|form| form == sent)
                            || source.without_unresolved_layout().is_some_and(|bare| {
                                serde_json::to_value(bare).is_ok_and(|form| form == sent)
                            }))
                }) {
                    *action = source.clone();
                } else if let Some(source) =
                    ReceivedAction::find(&incomplete, &sent, (*mode, key), index)
                {
                    *action = source.clone();
                }
            }
        }
    }

    pub fn rebind_keys(
        &mut self,
        client_id: &ClientId,
        keys_to_rebind: Vec<(InputMode, KeyWithModifier, Vec<Action>)>,
        keys_to_unbind: Vec<(InputMode, KeyWithModifier)>,
    ) -> (Option<Config>, bool) {
        let mut full_reconfigured_config = None;
        let mut config_changed = false;

        if !self.runtime_config.contains_key(client_id) {
            let base = self.base_client_configuration(client_id);
            self.runtime_config.insert(*client_id, base);
        }
        match self.runtime_config.get_mut(client_id) {
            Some(config) => {
                for (input_mode, key_with_modifier) in keys_to_unbind {
                    let keys_in_mode = config
                        .keybinds
                        .0
                        .entry(input_mode)
                        .or_insert_with(Default::default);
                    let removed = keys_in_mode.remove(&key_with_modifier);
                    if removed.is_some() {
                        config_changed = true;
                    }
                }
                for (input_mode, key_with_modifier, actions) in keys_to_rebind {
                    let keys_in_mode = config
                        .keybinds
                        .0
                        .entry(input_mode)
                        .or_insert_with(Default::default);
                    if keys_in_mode.get(&key_with_modifier) != Some(&actions) {
                        config_changed = true;
                        keys_in_mode.insert(key_with_modifier, actions);
                    }
                }
            },
            None => {
                log::error!(
                    "Could not find runtime or saved configuration for client, cannot rebind keys"
                );
            },
        }
        if config_changed {
            self.recompute_effective_keybinds();
            full_reconfigured_config = Some(self.get_client_configuration(client_id));
        }
        self.forget_transient(client_id);

        (full_reconfigured_config, config_changed)
    }
    /// Mark the keybindings a save wrote as saved. `saved` is the saved config with `changes`
    /// applied the way the loader applies them, so it equals what the file now loads. Every
    /// client's and the detached runtime config get the same bindings; their other runtime
    /// settings are kept, unsaved. Apply the same bindings to the disk comparison so the
    /// caller can recognize the watcher's echo without hiding other edits.
    /// Returns the clients whose effective configuration changed, or [`ClientId::NONE`] when no
    /// client is attached and the session-wide configuration changed.
    fn commit_saved_keybinds(
        &mut self,
        saved: Config,
        changes: &[yinz_config::editor::KeybindingChange],
    ) -> Vec<(ClientId, Config)> {
        let mut clients: Vec<_> = self.runtime_config.keys().copied().collect();
        if clients.is_empty() {
            clients.push(ClientId::NONE);
        }
        let before: Vec<_> = clients
            .iter()
            .map(|client| self.get_client_configuration(client))
            .collect();
        for config in self
            .runtime_config
            .values_mut()
            .chain(self.detached_runtime_config.iter_mut())
            .chain(self.disk_view.iter_mut())
        {
            for change in changes {
                let bindings = config.keybinds.0.entry(change.mode).or_default();
                match saved
                    .keybinds
                    .get_actions_for_key_in_mode(&change.mode, &change.key)
                {
                    Some(actions) => {
                        bindings.insert(change.key.clone(), actions.clone());
                    },
                    None => {
                        bindings.remove(&change.key);
                    },
                }
            }
        }
        self.materialize_application_theme_source();
        self.saved_config = saved;
        self.recompute_effective_keybinds();
        clients
            .into_iter()
            .zip(before)
            .filter_map(|(client, before)| {
                let after = self.get_client_configuration(&client);
                (after != before).then_some((client, after))
            })
            .collect()
    }
    /// Keep detached changes as session state without retaining a synthetic client entry.
    fn forget_transient(&mut self, client_id: &ClientId) {
        if *client_id == ClientId::NONE {
            self.detached_runtime_config = self.runtime_config.remove(client_id);
            self.remove_client(ClientId::NONE);
        }
    }

    pub fn register_plugin_default_keybinds(
        &mut self,
        plugin_id: PluginId,
        keybinds: Keybinds,
    ) -> Vec<(ClientId, Config)> {
        if keybinds.0.is_empty() {
            self.plugin_default_keybinds.remove(&plugin_id);
        } else {
            self.plugin_default_keybinds.insert(plugin_id, keybinds);
        }
        self.recompute_effective_keybinds();
        self.runtime_config
            .keys()
            .copied()
            .map(|client_id| (client_id, self.get_client_configuration(&client_id)))
            .collect()
    }

    pub(super) fn with_plugin_defaults(&self, mut config: Config) -> Config {
        for defaults in self.plugin_default_keybinds.values() {
            for (mode, bindings) in &defaults.0 {
                let effective = config.keybinds.0.entry(*mode).or_default();
                for (key, actions) in bindings {
                    effective
                        .entry(key.clone())
                        .or_insert_with(|| actions.clone());
                }
            }
        }
        config
    }

    /// Whether `client` still has its own configuration. Detaching removes it first.
    pub(super) fn has_client(&self, client: &ClientId) -> bool {
        self.runtime_config.contains_key(client)
    }

    /// The bindings in effect for `client`, or for the session without a client, and who bound
    /// each one. A client whose configuration has gone counts as no client. `key` keeps only
    /// that key, in every mode.
    pub(super) fn key_bindings(
        &self,
        client: Option<ClientId>,
        key: Option<&KeyWithModifier>,
    ) -> KeyBindings {
        let client = client.filter(|client| self.has_client(client));
        let configured = self.get_client_configuration(&client.unwrap_or(ClientId::NONE));
        // Real key handling reads the same map. Without a client that map has no plugin
        // defaults, so add them here.
        let detached;
        let effective = match &client {
            Some(client) => self.get_client_keybinds(client),
            None => {
                detached = self.with_plugin_defaults(configured.clone()).keybinds;
                &detached
            },
        };
        // The precedence of `with_plugin_defaults`: configuration, then the lowest plugin ID.
        let owner = |mode: &InputMode, key: &KeyWithModifier| {
            let binds = |keybinds: &Keybinds| {
                keybinds
                    .0
                    .get(mode)
                    .is_some_and(|bindings| bindings.contains_key(key))
            };
            if binds(&configured.keybinds) {
                return None;
            }
            self.plugin_default_keybinds
                .iter()
                .find_map(|(plugin, defaults)| binds(defaults).then_some(*plugin))
        };
        let mut bindings: Vec<_> = effective
            .0
            .iter()
            .flat_map(|(mode, bindings)| {
                bindings
                    .iter()
                    .map(move |(bound, actions)| (mode, bound, actions))
            })
            .filter(|(_, bound, _)| key.is_none_or(|key| key == *bound))
            .collect();
        bindings.sort_by(|a, b| (a.0, a.1).cmp(&(b.0, b.1)));
        KeyBindings {
            client,
            keys: bindings
                .into_iter()
                .map(|(mode, key, actions)| KeyBinding {
                    mode: format!("{mode:?}").to_lowercase(),
                    key: key.to_string(),
                    actions: actions.iter().map(action_json).collect(),
                    plugin: owner(mode, key),
                })
                .collect(),
        }
    }

    fn recompute_effective_keybinds(&mut self) {
        self.editor_effective.clear();
        self.editor_effective = self
            .runtime_config
            .keys()
            .map(|id| (*id, self.get_client_configuration(id)))
            .collect();
        self.refresh_effective_keybinds();
    }

    fn refresh_effective_keybinds(&mut self) {
        if self.plugin_default_keybinds.is_empty() {
            self.effective_keybinds.clear();
            return;
        }
        self.effective_keybinds = self
            .editor_effective
            .iter()
            .map(|(id, config)| (*id, self.with_plugin_defaults(config.clone()).keybinds))
            .collect();
    }
}

/// `action` as JSON for a report. Swap layouts are left out, because their pane-count constraints
/// cannot be JSON object keys. Any other action that JSON refuses is shown by name with the error,
/// so that it never hides that its key is bound.
fn action_json(action: &Action) -> serde_json::Value {
    fn drop_swap_layouts(layout: Option<&mut serde_json::Value>) {
        if let Some(fields) = layout.and_then(serde_json::Value::as_object_mut) {
            fields.remove("swap_tiled_layouts");
            fields.remove("swap_floating_layouts");
        }
    }
    let name = action.to_string();
    let mut action = action.clone();
    match &mut action {
        Action::SkipConfirm { action } => {
            return serde_json::json!({ name: { "action": action_json(action) } });
        },
        Action::NewTab {
            swap_tiled_layouts,
            swap_floating_layouts,
            ..
        } => {
            *swap_tiled_layouts = None;
            *swap_floating_layouts = None;
        },
        Action::OverrideLayout { tabs, .. } => {
            for tab in tabs {
                tab.swap_tiled_layouts = None;
                tab.swap_floating_layouts = None;
            }
        },
        _ => {},
    }
    let mut value = match serde_json::to_value(&action) {
        Ok(value) => value,
        Err(error) => return serde_json::json!({ name: { "error": error.to_string() } }),
    };
    match &action {
        Action::NewTab { .. } => drop_swap_layouts(value.get_mut(&name)),
        Action::OverrideLayout { .. } => {
            let tabs = value
                .get_mut(&name)
                .and_then(|fields| fields.get_mut("tabs"))
                .and_then(serde_json::Value::as_array_mut);
            for tab in tabs.into_iter().flatten() {
                drop_swap_layouts(Some(tab));
            }
        },
        _ => {},
    }
    value
}

/// Owned paths and comparison state for checking a save outside the session lock.
struct DiskSource {
    dirs: ConfigWatchDirs,
    main: Option<PathBuf>,
    runner_main: Option<MainConfigRevision>,
    previous: Option<Config>,
    runner_echo: bool,
    runner_only_baseline: PluginRunners,
}

enum RecoveryTarget<'a> {
    Peer,
    Threads {
        recover_children: bool,
        resolved: &'a PluginAliases,
    },
}

type RawTabs = Option<Vec<yinz_types::pane_tabs::PaneTabDescriptor>>;

#[derive(Default)]
struct WriterTabs {
    base: RawTabs,
    effective: RawTabs,
    theme: RawTabs,
}

struct SavedEdits {
    tab_edit: Option<TabEdit>,
    // Fully canceled patches still need to undo the effects of staging.
    touched_tabs: bool,
    overlay: String,
    patches: Vec<Patch>,
    options: yinz_types::input::options::Options,
    peer: String,
    threads: String,
    aliases: String,
}

impl SavedEdits {
    fn read(fragment: &str) -> Result<Self> {
        let mut document = fragment.parse().context("reading saved settings")?;
        let options = yinz_config::kdl::options::from_kdl(&document)
            .map_err(|e| anyhow!("{e}"))
            .context("parsing saved options")?;
        let patches = document
            .get(editor::EDITS_BLOCK)
            .map(editor::patches_from_kdl)
            .transpose()
            .map_err(|e| anyhow!("{e}"))
            .context("reading saved edits")?
            .unwrap_or_default();

        // Keep declarations with their ordered edits so resets see the same
        // base during restricted recovery as during a successful replay.
        let restricted = |sections: &[&str]| {
            let mut selected = document.clone();
            selected.nodes_mut().retain_mut(|node| {
                if node.name().value() != editor::EDITS_BLOCK {
                    return sections.contains(&node.name().value());
                }
                let edits = node.ensure_children().nodes_mut();
                edits.retain(|edit| {
                    edit.entries()
                        .first()
                        .and_then(|entry| entry.value().as_string())
                        .is_some_and(|root| sections.contains(&root))
                });
                !edits.is_empty()
            });
            selected.to_string()
        };
        let peer = restricted(&["keybinds"]);
        let threads = restricted(&["plugins", "overlay_tab_plugins"]);
        let aliases = document
            .get("plugins")
            .map(ToString::to_string)
            .unwrap_or_default();

        // A reset can materialize an omitted list or restore a removed node
        // at its new position. Use the managed writer's path cancellation
        // rules on just this save, keeping declarations as the reset base.
        let declaration = document.get("overlay_tab_plugins").cloned();
        let tabs: Vec<_> = patches
            .iter()
            .filter(|p| {
                p.path
                    .first()
                    .is_some_and(|root| root == "overlay_tab_plugins")
            })
            .cloned()
            .collect();
        let touched_tabs = declaration.is_some() || !tabs.is_empty();
        document.nodes_mut().clear();
        if !tabs.is_empty() {
            document.nodes_mut().push(
                editor::patches_to_kdl(&tabs)
                    .map_err(|e| anyhow!("{e}"))
                    .context("preparing saved overlay edits")?,
            );
        }
        let mut managed = Default::default();
        yinz_config::config::merge_kdl_fragment(&mut managed, &document);
        let surviving = managed
            .get(editor::EDITS_BLOCK)
            .map(editor::patches_from_kdl)
            .transpose()
            .map_err(|e| anyhow!("{e}"))
            .context("reading surviving overlay edits")?
            .unwrap_or_default();
        let tab_edit = if declaration.is_some() || surviving.iter().any(|p| p.path.len() == 1) {
            Some(TabEdit::WholeList)
        } else if !surviving.is_empty() {
            Some(TabEdit::Child)
        } else {
            None
        };
        if surviving.is_empty() {
            managed.nodes_mut().clear();
        }
        if let Some(mut declaration) = declaration {
            // EOF can terminate the original declaration, but edits may now follow it.
            declaration.set_trailing("\n");
            managed.nodes_mut().insert(0, declaration);
        }
        Ok(Self {
            tab_edit,
            touched_tabs,
            overlay: managed.to_string(),
            patches,
            options,
            peer,
            threads,
            aliases,
        })
    }

    fn project(&self, disk: &DiskSource, base: &Config) -> Option<RawTabs> {
        if self.tab_edit.is_none() {
            return Some(base.overlay_tab_plugins.clone());
        }
        Some(disk.replay(&self.overlay, base)?.overlay_tab_plugins)
    }

    fn replay(&self, disk: &DiskSource, fragment: &str, base: &Config) -> Option<Config> {
        let mut applied = disk.replay(fragment, base)?;
        if self.touched_tabs {
            applied.overlay_tab_plugins = self.project(disk, base)?;
        }
        Some(applied)
    }

    fn project_writer(
        &self,
        disk: &DiskSource,
        staged: &mut Config,
        original: &RawTabs,
    ) -> Option<()> {
        if self.tab_edit.is_some() {
            let mut base = staged.clone();
            base.overlay_tab_plugins.clone_from(original);
            staged.overlay_tab_plugins = self.project(disk, &base)?;
        } else if self.touched_tabs {
            staged.overlay_tab_plugins.clone_from(original);
        }
        Some(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TabEdit {
    Child,
    WholeList,
}

#[derive(Default)]
struct OverlayRecovery {
    tab_edit: Option<TabEdit>,
    tabs_replayed: bool,
    edited_cwds: HashSet<String>,
    missing_aliases: HashSet<String>,
}

impl DiskSource {
    fn observe(&self) -> (Instant, Option<DiskConfigObservation>) {
        let started = Instant::now();
        let config = self
            .dirs
            .observe_after_save(
                self.main.as_deref(),
                self.runner_main.as_ref(),
                self.previous
                    .as_ref()
                    .map_or(&self.runner_only_baseline, |view| &view.plugin_runners),
            )
            .map_err(|e| anyhow!("{}", e.diagnostic_message()))
            .context("checking saved configuration")
            .to_log()
            .ok();
        (started, config)
    }

    fn replay(&self, fragment: &str, resolved: &Config) -> Option<Config> {
        self.dirs
            .replay_saved_settings(self.main.as_deref(), resolved, fragment)
            .map_err(|e| anyhow!("{}", e.diagnostic_message()))
            .context("checking mixed save against resolved settings")
            .to_log()
            .ok()
    }

    fn mixed_scope(&self, fragment: &str, save: &mut PendingSave, resolved: &Config) -> SaveScope {
        let Some(old) = &self.previous else {
            return SaveScope::Settings;
        };
        // As in runner_projection, a second save can repeat the table while
        // its echo is still pending.
        if !self.runner_echo && old.plugin_runners == resolved.plugin_runners {
            return SaveScope::Settings;
        }
        if self.can_replay_mixed_save(fragment, old, resolved) {
            // Replay on the resolved view to separate settings shadowed by a
            // later layer from live overrides.
            let comparison = SavedEdits::read(fragment).to_log().ok().and_then(|edits| {
                let replayed = edits.replay(self, fragment, resolved)?;
                let writer = &save.writer_tabs;
                edits.project_writer(self, &mut save.candidate, &writer.effective)?;
                edits.project_writer(self, &mut save.source, &writer.theme)?;
                if let Some(live) = save.staged.runtime_config.get_mut(&save.client) {
                    edits.project_writer(self, live, &writer.base)?;
                }
                Some((edits, replayed))
            });
            let Some((edits, replayed)) = comparison else {
                // Keep the existing resolved fallback if a dependency vanished
                // after validation and we cannot compare the fragment.
                save.source = resolved.clone();
                save.candidate = Config {
                    plugin_runners: std::mem::take(&mut save.candidate.plugin_runners),
                    ..resolved.clone()
                };
                return SaveScope::MixedFallback;
            };
            // The writer already staged the fragment. Apply it to the other
            // clients' own bases while layout reads are outside the lock.
            reconcile_shadowed_settings(&mut save.candidate, &replayed, resolved);
            reconcile_shadowed_settings(&mut save.source, &replayed, resolved);
            let mut failed_replays = HashSet::new();
            let mut failed_peer_tabs = None;
            for (id, live) in &mut save.staged.runtime_config {
                if *id != save.client {
                    if let Some(applied) = edits.replay(self, fragment, live) {
                        *live = applied;
                    } else {
                        // An alias missing on this peer must not discard independent
                        // options or bindings, even when the request repeats the disk winner.
                        if let Ok(recovery) = self
                            .recover_saved_settings(&edits, live, RecoveryTarget::Peer)
                            .to_log()
                        {
                            failed_peer_tabs = recovery.tab_edit;
                        }
                        failed_replays.insert(*id);
                    }
                }
                reconcile_shadowed_settings(live, &replayed, resolved);
            }
            reconcile_overlay(&mut save.source, resolved);
            let background_aliases = reconcile_client_overlays(
                &mut save.candidate,
                &mut save.staged.runtime_config,
                resolved,
            );
            if save.staged.runtime_config.is_empty() {
                // A detached save still requires the full saved replacement.
                return SaveScope::MixedFallback;
            }
            // A peer may need only a mouse or keymap update. Replaying on
            // the active thread settings preserves omitted shared choices
            // even when the last client to set them needs no update.
            let active = save.staged.thread_config.as_ref();
            let recover_children = matches!(failed_peer_tabs, Some(TabEdit::Child));
            let (mut shared, recovery) = match edits.replay(self, fragment, active) {
                Some(shared) => (shared, None),
                None => {
                    let mut shared = active.clone();
                    let target = RecoveryTarget::Threads {
                        recover_children,
                        resolved: &resolved.plugins,
                    };
                    let recovery = self
                        .recover_saved_settings(&edits, &mut shared, target)
                        .to_log()
                        .unwrap_or_default();
                    (shared, Some(recovery))
                },
            };
            // A successful replay also tracks intermediate changes for clients
            // with different dependencies. During recovery an omitted group is
            // still shared if the winning aliases leave its inputs unchanged.
            let touches_tabs = overlay_identity_changed(active, &shared);
            reconcile_shadowed_settings(&mut shared, &replayed, resolved);
            let retained_tabs = !overlay_identity_changed(active, &shared);
            // The host resolves load_plugins against the delivered alias map.
            // Restore its session dependencies before checking tabs that may
            // use the same names, leaving unrelated thread aliases intact.
            shared.plugins.merge(background_aliases);
            // A child edit can keep tabs that don't use an independently
            // edited alias. Supply its missing base from the disk winner
            // before applying session overrides. Repeating an unchanged cwd
            // must not undo a live removal.
            if recover_children
                && let Some(recovery) = &recovery
                && recovery.tabs_replayed
            {
                for name in recovery.missing_aliases.intersection(&recovery.edited_cwds) {
                    if let Some(alias) = resolved.plugins.aliases.get(name)
                        && alias_cwd(old, name) != alias.initial_cwd.as_deref()
                    {
                        shared
                            .plugins
                            .aliases
                            .entry(name.clone())
                            .or_insert_with(|| alias.clone());
                    }
                }
            }
            let tabs_changed = overlay_identity_changed(active, &shared);
            // Keep a child edit's surviving siblings when a peer failed an
            // unrelated edit. Restoring a background alias can make tabs added
            // by the session editor collide even if the remaining list resolves.
            // In that case fall through to the reconciled writer's group.
            if recover_children
                && recovery.as_ref().is_none_or(|r| r.tabs_replayed)
                && let Ok(effective) =
                    save.staged.with_editor_overrides(&shared)
                // A URL-shaped name can resolve literally even when its alias
                // and the settings that the save edited are still missing.
                && recovery.as_ref().is_none_or(|r| {
                    effective.overlay_tab_plugins.iter().flatten().all(|tab| {
                        !r.missing_aliases.contains(&tab.location)
                            || effective.plugins.aliases.contains_key(&tab.location)
                    })
                })
            {
                return SaveScope::Mixed {
                    shared: Box::new(effective),
                    overlays: OverlayDelivery::Shared,
                };
            }
            // A nested cwd edit on an existing alias is complete after
            // reconciliation. Validate it with the retained group once, so a
            // private tab label cannot replace the other shared alias fields.
            // Full declarations and missing bases still need source selection.
            let needs_dependency = |recovery: &OverlayRecovery| {
                active.overlay_tab_plugins.iter().flatten().any(|tab| {
                    recovery.missing_aliases.contains(&tab.location)
                        || (!recovery.edited_cwds.contains(&tab.location)
                            && alias_cwd(active, &tab.location)
                                != alias_cwd(&shared, &tab.location))
                })
            };
            let overlays = match recovery {
                _ if failed_peer_tabs.is_some() || (retained_tabs && tabs_changed) => {
                    // Detection reads the first map and the screen keeps the
                    // last. Choose one reconciled group for the session.
                    let clients = &save.staged.runtime_config;
                    let source = if failed_peer_tabs.is_some() {
                        // A peer can receive recovered bindings while retaining
                        // private tabs. Take the explicit group from the writer
                        // even when its own bindings need no update.
                        clients.get(&save.client)
                    } else {
                        clients
                            .iter()
                            .filter(|(id, _)| !failed_replays.contains(*id))
                            .min_by_key(|(id, _)| **id)
                            .map(|(_, config)| config)
                    }
                    .unwrap_or(&save.candidate);
                    // The editor cache predates replay. Resolve overrides on the
                    // reconciled base so editor-only tabs bring their aliases too.
                    let effective = (!save.staged.editor_overrides.is_empty())
                        .then(|| save.staged.apply_editor_overrides(source.clone()));
                    copy_overlay(&mut shared, effective.as_ref().unwrap_or(source));
                    OverlayDelivery::Shared
                },
                Some(recovery) if recovery.tab_edit.is_some() || tabs_changed => {
                    OverlayDelivery::ClientTabsOnly
                },
                Some(recovery) if needs_dependency(&recovery) => {
                    OverlayDelivery::SharedIfSameTabs {
                        missing: recovery.missing_aliases,
                        failed_replays,
                    }
                },
                None if touches_tabs || tabs_changed => OverlayDelivery::ClientTabsOnly,
                _ => OverlayDelivery::Shared,
            };
            match overlays {
                OverlayDelivery::Shared => reconcile_overlay(&mut shared, resolved),
                // Recover missing dependencies on the active group before
                // considering a recipient's validated tabs as a fallback.
                OverlayDelivery::SharedIfSameTabs { .. } => {},
                OverlayDelivery::ClientTabsOnly => {
                    // The recipient supplies validated tabs and their dependencies.
                    // Drop the discarded list before editor validation so repairing
                    // it cannot replace unrelated live aliases with disk values.
                    shared.overlay_tab_plugins = None;
                    shared.overlay_tab_fallback = None;
                },
            }
            return SaveScope::Mixed {
                shared: Box::new(save.staged.apply_editor_overrides(shared)),
                overlays,
            };
        }
        // An in-place rewrite may temporarily omit unrelated settings. Check
        // the fragment against both observations before retaining the prior one.
        let same = SessionConfiguration::same_disk_settings;
        let matches = |view| {
            same(&save.candidate, view)
                || self
                    .replay(fragment, view)
                    .is_some_and(|applied| same(&applied, view))
        };
        if matches(resolved) && matches(old) {
            return SaveScope::MixedWithPriorSettings;
        }
        SaveScope::Settings
    }

    /// A nested cwd save must replay on each private alias. Only count directories
    /// supplied by this fragment, leaving independent disk edits for full delivery.
    fn can_replay_mixed_save(&self, fragment: &str, old: &Config, disk: &Config) -> bool {
        let prior = SessionConfiguration::normalized_disk_settings(old, disk);
        if prior != *disk {
            return false;
        }
        prior.same_settings(disk)
            || self.replay(fragment, old).is_some_and(|applied| {
                disk.plugins.aliases.keys().all(|name| {
                    alias_cwd(old, name) == alias_cwd(disk, name)
                        || alias_cwd(&applied, name) == alias_cwd(disk, name)
                })
            })
    }

    /// Recover options on both bases, bindings on each peer and alias
    /// dependencies on the shared thread payload.
    fn recover_saved_settings(
        &self,
        saved: &SavedEdits,
        live: &mut Config,
        target: RecoveryTarget<'_>,
    ) -> Result<OverlayRecovery> {
        live.options = live.options.merge(saved.options.clone());
        let patches = &saved.patches;
        let tab_edit = saved.tab_edit;
        // As in parse_config_layer, resolve actions with the peer's merged
        // layout options before applying option edits from this layer.
        if matches!(target, RecoveryTarget::Peer)
            && !saved.peer.is_empty()
            && let Some(applied) = self.replay(&saved.peer, live)
        {
            live.keybinds = applied.keybinds;
        }
        let catalog = editor::catalog();
        let edits: Vec<_> = patches
            .iter()
            .filter(|patch| {
                catalog
                    .iter()
                    .any(|setting| patch.path == [setting.name.as_str()])
            })
            .cloned()
            .collect();
        if !edits.is_empty() {
            let base = Config {
                options: live.options.clone(),
                ..Config::default()
            };
            live.options = editor::apply(&base, &edits)
                .map_err(|e| anyhow!("{e}"))
                .context("applying saved option edits")?
                .options;
        }
        let RecoveryTarget::Threads {
            recover_children,
            resolved,
        } = target
        else {
            return Ok(OverlayRecovery {
                tab_edit,
                ..Default::default()
            });
        };
        let mut recovery = OverlayRecovery {
            tab_edit,
            ..Default::default()
        };
        let restricted = saved.replay(self, &saved.threads, live);
        let edits: Vec<_> = patches
            .iter()
            .filter(|p| p.path.first().is_some_and(|root| root == "plugins"))
            .collect();
        // Even a successful restricted replay collapses nodes with different
        // arguments to one literal name. Track nested edits before that happens.
        if (restricted.is_none() || edits.iter().any(|p| p.path.len() > 2))
            && let Some(declared) = self.replay(&saved.aliases, live)
        {
            if restricted.is_some() {
                recovery.track_alias_edits(&declared.plugins, edits, resolved, true);
            } else {
                // Every reset reads the same post-declaration base, even
                // when earlier groups have already changed the live map.
                live.plugins = declared.plugins.clone();
                for group in AliasGroup::collect(&declared.plugins, &edits) {
                    let batch = group.batch(&edits);
                    let base = group.base(&declared.plugins);
                    let applied = self.replay_alias_edits(&mut live.plugins, &base, &batch);
                    recovery.track_alias_edits(&base.plugins, &batch, resolved, applied);
                }
            }
        }
        if let Some(applied) = restricted {
            live.plugins = applied.plugins;
            live.overlay_tab_plugins = applied.overlay_tab_plugins;
            recovery.tabs_replayed = true;
        } else if recover_children && let Some(tabs) = saved.project(self, live) {
            // Retry only surviving children after an unrelated alias failure.
            live.overlay_tab_plugins = tabs;
            recovery.tabs_replayed = true;
        }
        Ok(recovery)
    }

    fn replay_alias_edits(
        &self,
        plugins: &mut PluginAliases,
        base: &Config,
        batch: &[Patch],
    ) -> bool {
        let block = editor::patches_to_kdl(batch)
            .map_err(|e| anyhow!("{e}"))
            .with_context(|| {
                format!(
                    "preparing saved alias edits for {:?}",
                    base.plugins.aliases.keys()
                )
            })
            .to_log();
        if let Ok(block) = block
            && let Some(applied) = self.replay(&block.to_string(), base)
        {
            for name in base.plugins.aliases.keys() {
                plugins.aliases.remove(name);
            }
            plugins.merge(applied.plugins);
            true
        } else {
            false
        }
    }
}

// Serialized aliases and parents synthesized by patch_document have no arguments.
fn alias_node(name: &str) -> Node {
    Node {
        name: name.into(),
        arguments: vec![],
        properties: Default::default(),
        children: vec![],
    }
}

// Keep duplicate editor keys together for ambiguity checks, and distinct
// keys writing the same literal together for last-node-wins parsing.
#[derive(Default)]
struct AliasGroup {
    keys: HashSet<String>,
    names: HashSet<String>,
}

impl AliasGroup {
    fn collect(plugins: &PluginAliases, edits: &[&Patch]) -> Vec<Self> {
        let mut by_key: HashMap<String, Vec<String>> = HashMap::new();
        let mut by_name: HashMap<String, Vec<String>> = HashMap::new();
        let mut link = |key: String, name: &str| {
            by_name.entry(name.into()).or_default().push(key.clone());
            by_key.entry(key).or_default().push(name.into());
        };
        for name in plugins.aliases.keys() {
            link(editor::node_key(&alias_node(name)), name);
        }
        let mut targets = Vec::new();
        let mut whole_block = false;
        for patch in edits {
            if let Some(key) = patch.path.get(1) {
                targets.push(key.clone());
                if patch.path.len() > 2 {
                    // An absent ancestor can be created even after a removal.
                    // Link its possible key without inserting it into the base.
                    link(key.clone(), key);
                    link(editor::node_key(&alias_node(key)), key);
                } else if let Some(node) = &patch.node {
                    link(editor::node_key(node), &node.name);
                }
            } else {
                whole_block = true;
                if let Some(block) = &patch.node {
                    for node in &block.children {
                        link(editor::node_key(node), &node.name);
                    }
                }
            }
        }
        if whole_block {
            // A replacement also deletes entries omitted from the new block.
            targets.extend(by_key.keys().cloned());
        }

        let mut groups = Vec::new();
        for target in &targets {
            by_key.entry(target.clone()).or_default();
        }
        for target in targets {
            if !by_key.contains_key(&target) {
                continue;
            }
            let mut group = Self::default();
            let mut pending = vec![target];
            while let Some(key) = pending.pop() {
                let Some(names) = by_key.remove(&key) else {
                    continue;
                };
                for name in names {
                    pending.extend(by_name.remove(&name).unwrap_or_default());
                    group.names.insert(name);
                }
                group.keys.insert(key);
            }
            groups.push(group);
        }
        groups
    }

    fn base(&self, plugins: &PluginAliases) -> Config {
        let mut base = Config::default();
        for name in &self.names {
            if let Some(alias) = plugins.aliases.get(name) {
                base.plugins.aliases.insert(name.clone(), alias.clone());
            }
        }
        base
    }

    fn batch(&self, edits: &[&Patch]) -> Vec<Patch> {
        edits
            .iter()
            .filter(|p| p.path.get(1).is_none_or(|key| self.keys.contains(key)))
            .map(|&edit| {
                let mut patch = edit.clone();
                if patch.path.len() == 1
                    && let Some(block) = &mut patch.node
                {
                    block
                        .children
                        .retain(|node| self.names.contains(&node.name));
                }
                patch
            })
            .collect()
    }
}

#[derive(Default)]
struct NestedAliasEdits<'a> {
    synthesized: bool,
    edits: Vec<&'a Patch>,
}

impl NestedAliasEdits<'_> {
    fn missing_name(&self, original: &[Node], resolved: &PluginAliases) -> Option<String> {
        let path = &self.edits.first()?.path;
        // A rejected removal leaves the original base in place. A synthetic
        // parent alone cannot tell us which literal was missing.
        if !self.synthesized
            || editor::find_node(original, &path[..2]).is_some()
            || !needs_alias_base(&self.edits)
        {
            return None;
        }
        let target = &path[1];
        let mut matches = resolved
            .aliases
            .keys()
            .filter(|n| editor::node_key(&alias_node(n)) == *target);
        match (matches.next(), matches.next()) {
            (Some(name), None) => Some(name.clone()),
            (None, None) if editor::node_key(&alias_node(target)) == *target => {
                Some(target.clone())
            },
            _ => None,
        }
    }

    fn edits_cwd(&self) -> bool {
        self.edits
            .iter()
            .rev()
            .find(|p| matches!(p.path.as_slice(), [_,_,field] if field == "cwd"))
            .is_some_and(|p| !p.reset)
    }
}

impl OverlayRecovery {
    fn track_alias_edits<'a>(
        &mut self,
        base: &PluginAliases,
        batch: impl IntoIterator<Item = &'a Patch>,
        resolved: &PluginAliases,
        applied: bool,
    ) {
        // Only alias names and arguments determine target identity. Let the
        // editor handle position, implicit parents and ambiguous matches.
        let mut root = alias_node("plugins");
        root.children = base.aliases.keys().map(|n| alias_node(n)).collect();
        let original = vec![root];
        let mut nodes = original.clone();
        let mut nested: HashMap<(String, String), NestedAliasEdits> = HashMap::new();
        for patch in batch {
            let mut edit = patch.clone();
            if patch.reset {
                edit.node = editor::find_node(&original, &patch.path).cloned();
            }
            match patch.path.as_slice() {
                [_] => nested.clear(),
                [_, key] => nested.retain(|(k, _), _| k != key),
                [_, key, ..] => {
                    if let Some(node) = editor::find_node(&nodes, &patch.path[..2]) {
                        nested
                            .entry((key.clone(), node.name.clone()))
                            .or_default()
                            .edits
                            .push(patch);
                    } else {
                        // The new parent can share a key with a different literal.
                        let actual = editor::node_key(&alias_node(key));
                        nested.insert(
                            (actual, key.clone()),
                            NestedAliasEdits {
                                synthesized: true,
                                edits: vec![patch],
                            },
                        );
                    }
                },
                _ => {},
            }
            if editor::patch_document(&mut nodes, &edit).is_err() {
                return;
            }
        }

        // Parsing takes the last node for each name, even when an earlier
        // node was edited in place more recently.
        let mut seen = HashSet::new();
        for node in nodes.iter().flat_map(|root| &root.children).rev() {
            if !seen.insert(&node.name) {
                continue;
            }
            let Some(request) = nested.get(&(editor::node_key(node), node.name.clone())) else {
                continue;
            };
            let name = if applied {
                node.name.clone()
            } else if let Some(name) = request.missing_name(&original, resolved) {
                self.missing_aliases.insert(name.clone());
                name
            } else {
                continue;
            };
            if request.edits_cwd() {
                self.edited_cwds.insert(name);
            }
        }
    }
}

// A nested reset can leave an empty, invalid alias on an absent base even
// when it canceled the only edit. Check for edits that still need a base.
fn needs_alias_base(batch: &[&Patch]) -> bool {
    let mut resets = HashSet::new();
    for edit in batch.iter().rev() {
        if edit.reset {
            resets.insert(edit.path.as_slice());
        } else if edit.path.len() > 2
            && !(1..=edit.path.len()).any(|end| resets.contains(&edit.path[..end]))
        {
            return true;
        }
    }
    false
}

/// RunPlugin equality tracks plugin identity. An alias also supplies the
/// working directory for fresh launches, including resolved overlay tabs.
fn alias_cwd<'a>(config: &'a Config, name: &str) -> Option<&'a Path> {
    config.plugins.aliases.get(name)?.initial_cwd.as_deref()
}

fn overlay_identity_changed(before: &Config, after: &Config) -> bool {
    before.overlay_tab_plugins != after.overlay_tab_plugins
        || before.overlay_tab_plugins.iter().flatten().any(|tab| {
            before.plugins.aliases.get(&tab.location) != after.plugins.aliases.get(&tab.location)
        })
}

fn shared_settings_changed(active: &Config, outgoing: &Config) -> bool {
    // The last recipient can have different private settings from the writer.
    // Compare the final shared payload without using those differences to force a send.
    let mut previous = active.clone();
    previous.keybinds.clone_from(&outgoing.keybinds);
    previous.options.mouse_mode = outgoing.options.mouse_mode;
    previous.options.default_mode = outgoing.options.default_mode;
    previous.ui.pane_frames.hide_session_name = outgoing.ui.pane_frames.hide_session_name;
    previous.plugin_runners.clone_from(&outgoing.plugin_runners);
    !previous.same_settings(outgoing)
}

/// Undo just the changes made by replaying a mixed fragment over its disk
/// winners. Both the writer and the application theme have their own base.
/// Runner names are reconciled separately, including pending runtime edits.
fn reconcile_shadowed_settings(live: &mut Config, replayed: &Config, disk: &Config) {
    use yinz_config::theme::Themes;
    use yinz_types::{envs::EnvironmentVariables, input::hooks::Hooks, input::web::WebConfig};

    // Use typed fields so paths, explicit resets and settings without a KDL
    // spelling survive. Destructure each section exhaustively as it evolves.
    macro_rules! fields {
        ($section:ident: $ty:ident { $($field:ident),+ $(,)? }) => {
            let $ty { $($field),+ } = &disk.$section;
            $(if replayed.$section.$field != *$field {
                live.$section.$field.clone_from($field);
            })+
        };
    }
    fields!(options: Options {
        tab_groups, agent_theme_mapping, simplified_ui, disable_splash_screen, screensaver,
        screensaver_idle_timeout, theme, theme_dark, theme_light, explicit_theme_hue,
        default_mode, default_shell, default_cwd, default_layout, layout_dir, theme_dir,
        user_plugin_dir, mouse_mode, agent_double_escape, detachable_panes, pane_frames,
        pane_animations, background_opacity, pane_frame_style, notification_position,
        notification_timeout, mirror_session, on_force_close, scroll_buffer_size, max_agent_width,
        copy_command, copy_clipboard, copy_on_select, osc8_hyperlinks, scrollback_editor,
        session_name, attach_to_session, auto_layout, session_serialization, host_id,
        serialize_pane_viewport, scrollback_lines_to_serialize, styled_underlines,
        serialization_interval, disable_session_metadata, support_kitty_keyboard_protocol,
        report_modifier_keys, support_kitty_graphics_protocol, stacked_resize,
        agent_pane_min_columns, agent_pane_min_rows, stacked_pane_list, advanced_mouse_actions,
        mouse_scroll_resize, mouse_hover_effects, mouse_hover_pane_highlight, mouse_hover_tips,
        mouse_hover_bars, mouse_hover_plugins, visual_bell, focus_follows_mouse,
        mouse_click_through, context_menu_on_right_click, context_menu_override_agent_mouse,
        osc133_command_selection, word_separators, host_notification_protocol,
        post_command_discovery_hook, nested_session_handling,
        dangerously_enable_paste_buffer_read, locked_escape_timeout_ms,
    });
    fields!(terminal: TerminalConfig {
        font_family, font_bold, font_italic, font_bold_italic, font_size, font_weight,
        font_ligatures, font_features, system_fonts, line_height, cell_width, baseline_offset,
        underline_offset, underline_thickness, padding, padding_top, padding_right,
        padding_bottom, padding_left, padding_balance, padding_color, notch_mode, notch_width,
        notch_height, tall_tabs, minimum_contrast, opacity,
        opacity_mode, blur, startup_mode, initial_columns, initial_rows, cursor_style,
        macos_option_as_alt, cursor_blink, cursor_trail, cursor_unfocused_hollow,
        smooth_scrolling, scroll_animation_duration, scroll_momentum, scroll_momentum_friction,
        bookmark_swipe, bookmark_swipe_duration, button_depth, open_links,
        middle_click_paste,
        remote_transport, quic_keep_alive_ms, predictive_echo, button_pressed_depth, button_edge,
        button_font, button_font_weight, button_font_italic, button_font_size, title_font,
        title_font_weight, title_font_italic, title_font_size, background_image, remote_background_images,
    });
    fields!(web: WebConfig {
        enabled, address, port, allow_non_loopback, plugin, allowed_hosts, allowed_origins,
        tailscale_users, session_days, https_port_hint,
    });

    // These sections are replaced as a unit by a layer.
    if replayed.ui != disk.ui {
        live.ui = disk.ui;
    }
    if replayed.context_menu != disk.context_menu {
        live.context_menu.clone_from(&disk.context_menu);
    }
    if replayed.overlay_tab_plugins != disk.overlay_tab_plugins {
        live.overlay_tab_plugins
            .clone_from(&disk.overlay_tab_plugins);
    }
    if replayed.background_plugins_cleared != disk.background_plugins_cleared {
        live.background_plugins_cleared = disk.background_plugins_cleared;
    }
    for entry in replayed
        .background_plugins
        .difference(&disk.background_plugins)
    {
        live.background_plugins.remove(entry);
    }
    live.background_plugins.extend(
        disk.background_plugins
            .difference(&replayed.background_plugins)
            .cloned(),
    );

    // Named entries and bindings layer independently of their siblings.
    macro_rules! entries {
        ($section:ident, $ty:ident, $($access:tt)+) => {{
            let applied = &replayed.$section.$($access)+;
            let winners = &disk.$section.$($access)+;
            if applied != winners {
                let mut entries = live.$section.$($access)+.clone();
                for key in applied.keys() {
                    if !winners.contains_key(key) {
                        entries.remove(key);
                    }
                }
                for (key, winner) in winners.iter() {
                    if applied.get(key) != Some(winner) {
                        entries.insert(key.clone(), winner.clone());
                    }
                }
                live.$section = $ty::from_data(entries);
            }
        }};
    }
    entries!(plugins, PluginAliases, aliases);
    // RunPlugin equality skips cwd. A nested cwd edit leaves the live
    // location and user settings intact, while declarations already replaced them.
    for (name, winner) in &disk.plugins.aliases {
        if alias_cwd(replayed, name) != winner.initial_cwd.as_deref()
            && let Some(alias) = live.plugins.aliases.get_mut(name)
        {
            alias.initial_cwd.clone_from(&winner.initial_cwd);
        }
    }
    macro_rules! named {
        ($section:ident) => {
            if replayed.$section != disk.$section {
                live.$section.retain(|name, _| {
                    disk.$section.contains_key(name) || !replayed.$section.contains_key(name)
                });
                for (name, winner) in &disk.$section {
                    if replayed.$section.get(name) != Some(winner) {
                        live.$section.insert(name.clone(), winner.clone());
                    }
                }
            }
        };
    }
    named!(plugin_text_sizes);
    named!(macros);
    entries!(env, EnvironmentVariables, inner());
    entries!(themes, Themes, inner());
    entries!(hooks, Hooks, inner());
    if replayed.keybinds == disk.keybinds {
        return;
    }
    for change in yinz_config::editor::keybinding_changes(&replayed.keybinds, &disk.keybinds) {
        let bindings = live.keybinds.get_input_mode_mut(&change.mode);
        if let Some(actions) = change.actions {
            bindings.insert(change.key, actions);
        } else {
            bindings.remove(&change.key);
        }
    }
}

fn reconcile_client_overlays(
    candidate: &mut Config,
    clients: &mut HashMap<ClientId, Config>,
    disk: &Config,
) -> PluginAliases {
    reconcile_overlay(candidate, disk);
    let mut shared = BackgroundPluginConfiguration::from_config(candidate).aliases;
    for live in clients.values_mut() {
        live.plugins.merge(shared.clone());
    }
    // Disk declarations can work with a client's private aliases even when
    // the corresponding disk aliases would collide with a shared plugin.
    // Keep the original declarations until we know the final shared aliases.
    let mut fallback = Config {
        overlay_tab_plugins: disk.overlay_tab_plugins.clone(),
        ..Default::default()
    };
    let needs_alias_repair = clients.values().any(|live| {
        if live.resolved_overlay_tab_plugins().is_ok() {
            return false;
        }
        fallback.plugins.clone_from(&live.plugins);
        fallback.resolved_overlay_tab_plugins().is_err()
    });
    // If even restoring private dependencies cannot help, correct the
    // shared source that base_client_configuration reapplies to everyone.
    fallback.plugins.clone_from(&disk.plugins);
    fallback.plugins.merge(shared.clone());
    if needs_alias_repair && fallback.resolved_overlay_tab_plugins().is_err() {
        restore_overlay_aliases(candidate, disk);
        reconcile_overlay(candidate, disk);
        shared = BackgroundPluginConfiguration::from_config(candidate).aliases;
        for live in clients.values_mut() {
            live.plugins.merge(shared.clone());
        }
        fallback.plugins.clone_from(&disk.plugins);
    }
    for live in clients.values_mut() {
        reconcile_overlay(live, &fallback);
    }
    shared
}

fn reconcile_overlay(live: &mut Config, disk: &Config) {
    if live.resolved_overlay_tab_plugins().is_err() {
        live.overlay_tab_plugins
            .clone_from(&disk.overlay_tab_plugins);
        if live.resolved_overlay_tab_plugins().is_err() {
            restore_overlay_aliases(live, disk);
        }
    }
}

fn copy_overlay(live: &mut Config, source: &Config) {
    restore_overlay_aliases(live, source);
    live.overlay_tab_plugins
        .clone_from(&source.overlay_tab_plugins);
    live.overlay_tab_fallback
        .clone_from(&source.overlay_tab_fallback);
}

fn restore_overlay_aliases(live: &mut Config, source: &Config) {
    for tab in source.overlay_tab_plugins.iter().flatten() {
        let name = &tab.location;
        if let Some(alias) = source.plugins.aliases.get(name) {
            live.plugins.aliases.insert(name.clone(), alias.clone());
        } else {
            live.plugins.aliases.remove(name);
        }
    }
}

/// Run a change of the configuration, then tell the user about the bindings that it left without
/// a layout. The layouts are read outside the session lock, and a binding that had the problem
/// before is not reported again.
pub(super) fn reporting_new_layout_problems<T>(
    session_data: &Arc<RwLock<Option<SessionMetaData>>>,
    change: impl FnOnce() -> T,
) -> T {
    with_new_layout_problems(session_data, change).0
}

/// [`reporting_new_layout_problems`], for a caller that passes them on as well.
fn with_new_layout_problems<T>(
    session_data: &Arc<RwLock<Option<SessionMetaData>>>,
    change: impl FnOnce() -> T,
) -> (T, Vec<LayoutProblem>) {
    let before = unresolved_layouts(session_data);
    let result = change();
    let problems = layout_problems_where(session_data, |client, _| {
        let known = before.get(&client);
        move |unresolved| !known.is_some_and(|known| known.bindings.contains(unresolved))
    });
    for problem in &problems {
        log::error!("A layout could not be loaded. {problem}");
    }
    if let Some(text) = yinz_config::layout_problems::notice(&problems) {
        with_session(session_data, |session| {
            session
                .senders
                .send_to_screen(ScreenInstruction::Notify(text, None, None, None))
        })
        .and_then(|sent| sent.unwrap_or(Ok(())))
        .context("reporting bindings without a layout")
        .non_fatal();
    }
    (result, problems)
}

fn unresolved_layouts(session_data: &Arc<RwLock<Option<SessionMetaData>>>) -> UnresolvedByClient {
    with_session(session_data, |session| {
        session.session_configuration.unresolved_layouts()
    })
    .to_log()
    .ok()
    .flatten()
    .unwrap_or_default()
}

/// The bindings without a layout that `select` picks for a client and its fragment directory.
/// One that several clients have is given once.
fn layout_problems_where<F: Fn(&UnresolvedLayout) -> bool>(
    session_data: &Arc<RwLock<Option<SessionMetaData>>>,
    select: impl Fn(ClientId, Option<&Path>) -> F,
) -> Vec<LayoutProblem> {
    let mut seen = HashSet::new();
    let mut problems = vec![];
    for (client, now) in unresolved_layouts(session_data) {
        let picked = select(client, now.fragment_dir.as_deref());
        let found = now.bindings.into_iter().filter(picked).collect();
        for problem in yinz_config::layout_problems::explain(found, now.effective_dir.as_deref()) {
            if seen.insert((problem.binding.clone(), problem.message.clone())) {
                problems.push(problem);
            }
        }
    }
    problems
}

/// What to tell the caller of an applied `yinz action reconfigure` about the bindings in its
/// `fragment` that have no layout. It is told each time, also about a binding that the session
/// already had: a repeated command must not look as if it had repaired the first one. `new` are
/// the problems that the change brought, for a fragment that does not parse without the session's
/// settings.
fn fragment_layout_error(
    fragment: &str,
    new: Vec<LayoutProblem>,
    session_data: &Arc<RwLock<Option<SessionMetaData>>>,
) -> Option<String> {
    let mut problems = layout_problems_where(session_data, |_, layout_dir| {
        let named = Config::from_kdl_in(fragment, None, layout_dir)
            .map(|config| config.unresolved_layouts())
            .unwrap_or_default();
        move |unresolved| named.contains(unresolved)
    });
    if problems.is_empty() {
        problems = new;
    }
    let lines: Vec<_> = problems.iter().map(ToString::to_string).collect();
    (!lines.is_empty()).then(|| {
        format!(
            "The change was applied, but a layout could not be loaded:\n{}",
            lines.join("\n")
        )
    })
}

/// Log the bindings whose layout did not load. `setup --check` reads only the files on disk, and
/// this names the bindings of the session's layout too.
pub(super) fn log_layout_problems(config: &Config, layout_dir: Option<&Path>) {
    for problem in config.layout_problems(layout_dir) {
        log::error!("A layout could not be loaded. {problem}");
    }
}

/// The server serializes saves and deliveries. A queued read overtaken by a save
/// may include an independent edit, so ask the watcher to settle the layers again.
pub(super) fn handle_disk_change(
    session_data: &Arc<RwLock<Option<SessionMetaData>>>,
    change: DiskConfigChange,
) -> Result<DiskConfigDelivery> {
    let config = change.config.clone();
    let delivered = with_session_mut(session_data, |session| {
        if session
            .session_configuration
            .last_disk_check
            .is_some_and(|check| change.read_started <= check)
        {
            return (DiskConfigDelivery::Retry, None);
        }
        session.publish_disk_config(change);
        let layout_dir = session.session_configuration.layout_dir();
        (DiskConfigDelivery::Accepted, layout_dir)
    })?;
    let Some((delivery, layout_dir)) = delivered else {
        return Ok(DiskConfigDelivery::Stop);
    };
    if delivery == DiskConfigDelivery::Accepted {
        log_layout_problems(&config, layout_dir.as_deref());
    }
    Ok(delivery)
}

impl SessionMetaData {
    /// The session's config search, from its runtime context.
    pub(crate) fn config_search(&self) -> Result<yinz_runtime::ConfigSearch> {
        Ok(self.senders.context()?.paths.config().clone())
    }

    /// Send the session's application theme to the screen when it changed. Called before
    /// any `Reconfigure` it accompanies and before a theme save closes its preview.
    pub(crate) fn publish_application_theme(&mut self) {
        if let Some(config) = self.session_configuration.take_application_theme_change() {
            self.senders
                .send_to_screen(ScreenInstruction::SetApplicationThemeConfig(config))
                .context("publishing the session's application theme")
                .non_fatal();
        }
    }

    fn disk_source(&self) -> DiskSource {
        let state = &self.session_configuration;
        let dirs = state
            .disk_dirs
            .clone()
            .unwrap_or_else(|| ConfigWatchDirs::Session {
                config_dir: self.config_dir.clone(),
                search: self.config_search().unwrap_or_default(),
            });
        DiskSource {
            dirs,
            main: self.config_file_path.clone(),
            runner_main: state.runner_main.clone(),
            previous: state.disk_view.clone(),
            runner_echo: state.runner_echo,
            runner_only_baseline: state.runner_only_baseline.clone().unwrap_or_default(),
        }
    }

    /// `read` is what the disk held after the save.
    fn account_editor_save(
        staged: &mut SessionConfiguration,
        (started, view): (Instant, Option<DiskConfigObservation>),
    ) {
        staged.last_disk_check = Some(started);
        if let Some(view) = view {
            staged.runner_main = Some(view.main_revision);
            staged.account_disk_runners(&view.resolved.plugin_runners);
        }
        // The staged disk view contains only the bindings or paths we applied.
        // Other settings seen during the read still need their watcher delivery.
        // With an unknown startup baseline, let the first complete reload through.
        staged.pending_editor_reload = staged.disk_view.clone().or_else(|| {
            staged
                .disk_dirs
                .is_none()
                .then(|| staged.saved_config.clone())
        });
        staged.runner_echo = false;
    }

    fn publish_runners(&mut self) -> Result<()> {
        let state = &mut self.session_configuration;
        if state.runners != state.enqueued_runners {
            self.senders.replace_plugin_runners(&state.runners)?;
            state.enqueued_runners.clone_from(&state.runners);
        }
        Ok(())
    }

    fn written_event(&self, client: ClientId) {
        self.senders
            .send_to_plugin(PluginInstruction::ConfigWritten(client))
            .context("reporting configuration save")
            .non_fatal();
    }

    fn publish_disk_config(&mut self, change: DiskConfigChange) {
        let state = &self.session_configuration;
        let matches_axes_save = change.unchanged_managed_revision.is_some()
            && change.unchanged_managed_revision == state.startup_axes_save;
        let reload = change.requires_live_reload && !matches_axes_save;
        // A retry compares startup dimensions against the watcher's last accepted
        // read. A save may already have confirmed a different runner table here.
        if reload
            || !state.pending_runner_saves.is_empty()
            || state
                .confirmed_disk_runners()
                .is_some_and(|old| old != &change.config.plugin_runners)
        {
            let previous = state.saved_config.plugin_runners.clone();
            self.session_configuration.runner_main = Some(change.main_revision);
            let changes = if reload {
                self.session_configuration
                    .reload_saved_config(change.config)
            } else {
                self.session_configuration
                    .account_disk_runners(&change.config.plugin_runners);
                vec![]
            };
            let acknowledge = changes.is_empty()
                && previous != self.session_configuration.saved_config.plugin_runners;
            if self
                .try_propagate_configuration_changes(changes, true)
                .to_log()
                .is_err()
            {
                return;
            }
            if acknowledge {
                self.written_event(ClientId::NONE);
            }
        }
    }

    /// Tell the plugins that a config write failed: the file, when one was reached, and why,
    /// when it is known.
    fn report_config_write_failure(
        &self,
        file_path: Option<PathBuf>,
        reason: Option<String>,
    ) -> Result<()> {
        self.senders
            .send_to_plugin(PluginInstruction::FailedToWriteConfigToDisk { file_path, reason })
            .context("reporting a failed config write to the plugins")
    }

    /// A retiring manifest changes only its defaults. A full reload here would
    /// reconcile background declarations before the new instance publishes its identity.
    pub(crate) fn reset_manifest_keybinds(&mut self, plugin_id: PluginId) {
        let configuration = &mut self.session_configuration;
        if configuration
            .plugin_default_keybinds
            .remove(&plugin_id)
            .is_none()
        {
            return;
        }
        let previous = std::mem::take(&mut configuration.effective_keybinds);
        configuration.refresh_effective_keybinds();
        for &client in configuration.editor_effective.keys() {
            let keys = configuration.get_client_keybinds(&client);
            if previous.get(&client) == Some(keys) {
                continue;
            }
            self.locked_escapes.remove(&client);
            // The screen refreshes ModeUpdate using the plugin thread's keybind snapshot.
            self.senders
                .send_to_plugin(PluginInstruction::UpdateKeybinds(client, keys.clone()))
                .context("updating plugin keybindings after manifest retirement")
                .non_fatal();
            self.senders
                .send_to_screen(ScreenInstruction::UpdateKeybinds(client, keys.clone()))
                .context("updating screen keybindings after manifest retirement")
                .non_fatal();
        }
        for &client in self.keyboards.keys() {
            self.publish_navigation(client);
        }
    }

    /// Reconfigure every thread for the clients whose configuration changed, each with its
    /// plugins' default keybinds filled in, and cancel their pending locked escapes.
    pub fn propagate_configuration_changes(
        &mut self,
        config_changes: Vec<(ClientId, Config)>,
        config_was_written_to_disk: bool,
    ) {
        self.try_propagate_configuration_changes(config_changes, config_was_written_to_disk)
            .non_fatal();
    }

    fn try_propagate_configuration_changes(
        &mut self,
        config_changes: Vec<impl Into<thread_bus::ThreadConfigChange>>,
        config_was_written_to_disk: bool,
    ) -> Result<()> {
        self.publish_runners()?;
        let mut changes = Vec::with_capacity(config_changes.len());
        for change in config_changes {
            let mut change = change.into();
            self.locked_escapes.remove(&change.client_id);
            change.config = self
                .session_configuration
                .with_plugin_defaults(change.config);
            if change.client_id != ClientId::NONE {
                self.pending_mouse_updates.push((
                    change.client_id,
                    change.config.options.mouse_mode.unwrap_or(true),
                ));
            }
            changes.push(change);
        }
        if let Some(last) = changes.last() {
            self.default_shell = thread_bus::default_shell_action(&last.config.options);
            self.session_configuration.thread_config = Arc::new(last.config.clone());
        }
        self.publish_application_theme();
        self.senders.reconfigure_threads(
            changes,
            self.config_dir.as_deref(),
            self.session_configuration.site_plugin_dir.as_deref(),
            config_was_written_to_disk,
        );
        self.republish_keyboard_capabilities();
        Ok(())
    }
}

/// Where a configuration change made for a client lands. See [`configuration_target`].
struct ConfigurationTarget {
    /// That client while it is attached, otherwise [`ClientId::NONE`], which the threads apply
    /// session-wide.
    client_id: ClientId,
    /// The change is a departed client's while another client is attached, so only saving it
    /// may change the session: it is built on the saved config, and applied session-wide it
    /// would replace the settings the attached clients are running with.
    save_only: bool,
}

/// Where a configuration change made for `client_id` lands, or `None` when it is dropped: a
/// departed client's unsaved change while another client is attached. With nobody attached
/// there are no settings to replace, and the change applies session-wide.
fn configuration_target(
    client_id: ClientId,
    write_config_to_disk: bool,
    change: &str,
    session_state: &Arc<RwLock<SessionState>>,
) -> Result<Option<ConfigurationTarget>> {
    let session_state = session_state
        .read()
        .to_anyhow()
        .context("failed to read which clients are attached")?;
    if session_state.is_interactive(&client_id) {
        return Ok(Some(ConfigurationTarget {
            client_id,
            save_only: false,
        }));
    }
    let save_only = session_state.has_interactive_clients();
    if save_only && !write_config_to_disk {
        log::warn!(
            "dropping {change} for client {client_id}: it is not attached, the change is not \
             saved, and applying it would replace the attached clients' settings"
        );
        return Ok(None);
    }
    Ok(Some(ConfigurationTarget {
        client_id: ClientId::NONE,
        save_only,
    }))
}

/// `Reconfigure`, from a plugin or `yinz action`. A departed client's change applies
/// session-wide, as [`configuration_target`] decides.
pub(super) fn reconfigure_client(
    client_id: ClientId,
    config: String,
    write_config_to_disk: bool,
    session_state: &Arc<RwLock<SessionState>>,
    session_data: &Arc<RwLock<Option<SessionMetaData>>>,
) -> Result<bool> {
    reporting_new_layout_problems(session_data, || {
        let Some(target) = configuration_target(
            client_id,
            write_config_to_disk,
            "a reconfiguration",
            session_state,
        )?
        else {
            return Ok(false);
        };
        if inspect_reconfiguration(&config, write_config_to_disk)?.axes_only {
            return save_startup_axes(&config, session_data).map(|()| true);
        }
        reconfigure_target(
            target,
            config,
            write_config_to_disk
                .then_some(|fragment: &str| write_managed_config_fragment(session_data, fragment)),
            session_data,
        )?;
        // A session theme change can come without a per-client difference.
        with_session_mut(session_data, |session| session.publish_application_theme())?;
        Ok(false)
    })
}

/// The part of a submitted `fragment` that the live session applies: all of it, except a theme
/// whose file does not load. A save still writes the whole fragment.
fn live_fragment(
    fragment: &str,
    client: ClientId,
    session_data: &Arc<RwLock<Option<SessionMetaData>>>,
) -> Result<String> {
    if !fragment.contains("theme") {
        return Ok(fragment.to_owned());
    }
    // Read the theme directory outside the session lock.
    let source = with_session(session_data, |session| {
        (
            session.disk_source().dirs,
            session
                .session_configuration
                .get_client_configuration(&client),
        )
    })?;
    Ok(source
        .and_then(|(dirs, current)| dirs.without_broken_themes(&current, fragment))
        .unwrap_or_else(|| fragment.to_owned()))
}

fn reconfigure_target(
    target: ConfigurationTarget,
    fragment: String,
    write: Option<impl FnOnce(&str) -> Result<WriteResult>>,
    session_data: &Arc<RwLock<Option<SessionMetaData>>>,
) -> Result<Option<()>> {
    let config = live_fragment(&fragment, target.client_id, session_data)?;
    let saved_terminal = SavedTerminalReconfigure::read(&config, session_data)?;
    let Some(result) = with_session_mut(session_data, |session| {
        // Unsaved changes must be validated before any live state (including editor and
        // background-plugin state) changes. Save-only requests retain their existing policy.
        let mut staged = session.session_configuration.clone();
        let result = staged.reconfigure_runtime_config(
            &target.client_id,
            config.clone(),
            session.config_file_path.as_deref(),
            session.config_dir.as_deref(),
            &session.config_search()?,
        )?;
        let mut current = session
            .session_configuration
            .get_client_configuration(&target.client_id);
        let (candidate, changed) = result;
        let candidate = candidate.context("missing runtime configuration")?;
        if let Some(writer) = write {
            // A failed write cannot change the image read by the window.
            let defer = saved_terminal.defer_save(&current.terminal)
                || current.terminal.background_image() != candidate.terminal.background_image()
                || changed_remote_background_images(&current.terminal, &candidate.terminal);
            // The independent session theme can reject an alias valid only for this client.
            let source = session
                .session_configuration
                .application_theme_source_with(
                    &config,
                    session.config_dir.as_deref(),
                    &session.config_search()?,
                )?;
            // Keep the existing forced refresh for staged setting and identity
            // changes. A directory alone can be shadowed, so let the final
            // client and thread comparisons decide whether to deliver it.
            current.plugin_runners.clone_from(&candidate.plugin_runners);
            let state = &session.session_configuration;
            let save = PendingSave {
                writer_tabs: WriterTabs {
                    base: state
                        .base_client_configuration(&target.client_id)
                        .overlay_tab_plugins,
                    effective: current.overlay_tab_plugins.clone(),
                    theme: state.application_theme_source().overlay_tab_plugins.clone(),
                },
                client: target.client_id,
                source,
                force_writer: !target.save_only && current != candidate,
                candidate,
                changed,
                staged,
                apply_on_failure: !target.save_only && !defer,
            };
            Ok::<_, anyhow::Error>(Some((save, session.disk_source(), writer)))
        } else {
            staged.validate_shared_tabs(&session.session_configuration)?;
            validate_unsaved_native_settings(
                &current,
                &staged.get_client_configuration(&target.client_id),
                &saved_terminal,
            )?;
            // With nobody attached the change is session-wide, so it is the session's
            // theme too. A saved change reaches the source once it is written.
            if target.client_id == ClientId::NONE && !target.save_only {
                let source = staged.application_theme_source_with(
                    &config,
                    session.config_dir.as_deref(),
                    &session.config_search()?,
                )?;
                staged.set_application_theme_source(source);
            }
            session.session_configuration = staged;
            session.try_propagate_configuration_changes(
                changed
                    .then_some((target.client_id, candidate))
                    .into_iter()
                    .collect(),
                false,
            )?;
            Ok(None)
        }
    })?
    else {
        return Ok(None);
    };
    if let Some((mut save, disk, writer)) = result.context("failed to reconfigure")? {
        // The server loop serializes saves and watcher deliveries. Keep our place in that
        // loop, but let client routers use the live session throughout the file lock wait,
        // managed validation, persistence and checked reread.
        let (definitions, only) = Config::runner_fragment(&config).map_err(|e| anyhow!("{e}"))?;
        let edited_macros = yinz_config::macros::EditedMacros::read(&config)
            .map_err(|e| anyhow!("{e}"))
            .context("reading the macros to save")?;
        let written = writer(&fragment)?.map(|_| disk.observe());
        // Parsing actions can read layouts. Keep this check outside the session lock too.
        let scope = match &written {
            _ if only => SaveScope::Runners,
            Ok((_, Some(view))) if !definitions.is_empty() => {
                disk.mixed_scope(&config, &mut save, &view.resolved)
            },
            _ => SaveScope::Settings,
        };
        if let Ok((_, Some(view))) = &written {
            // A file that is read after the managed one can still define these macros. The
            // session must not hold an edit that the next reload would undo.
            let clients = save.staged.runtime_config.values_mut();
            for live in clients.chain([&mut save.candidate, &mut save.source]) {
                edited_macros.take_from(&view.resolved.macros, &mut live.macros);
            }
        }
        with_session_mut(session_data, |session| {
            update_new_saved_config(session, save, definitions, scope, written)
        })?
        .context("session is unavailable")??;
    }
    Ok(Some(()))
}

pub(super) fn reconfigure_all_clients(
    config: String,
    write_config_to_disk: bool,
    mut completion: Option<NotificationEnd>,
    session_state: &Arc<RwLock<SessionState>>,
    session_data: &Arc<RwLock<Option<SessionMetaData>>>,
) -> bool {
    let mut plugins = None;
    let (result, new_problems) = with_new_layout_problems(session_data, || -> Result<bool> {
        let inspected = inspect_reconfiguration(&config, write_config_to_disk)?;
        if inspected.axes_only {
            return save_startup_axes(&config, session_data).map(|()| true);
        }
        let client_ids = session_state
            .read()
            .to_anyhow()
            .context("read clients for reconfiguration")?
            .interactive_client_ids();
        // Validate the whole change before mutating live configuration. Background
        // declarations are session-wide; notify the plugin thread once for the batch.
        let client_ids = if client_ids.is_empty() {
            vec![ClientId::NONE]
        } else {
            client_ids
        };
        if write_config_to_disk {
            reconfigure_target(
                ConfigurationTarget {
                    client_id: client_ids[0],
                    save_only: false,
                },
                config.clone(),
                Some(|fragment: &str| write_managed_config_fragment(session_data, fragment)),
                session_data,
            )?
            .context("session is unavailable")?;
        } else {
            let config = live_fragment(&config, client_ids[0], session_data)?;
            let saved_terminal = SavedTerminalReconfigure::read(&config, session_data)?;
            with_session_mut(session_data, |session| -> Result<()> {
                let mut staged = session.session_configuration.clone();
                // `yinz action reconfigure` is session-wide, so it is the session's theme too.
                let source = staged.application_theme_source_with(
                    &config,
                    session.config_dir.as_deref(),
                    &session.config_search()?,
                )?;
                staged.set_application_theme_source(source);
                let mut changes = vec![];
                for client_id in client_ids {
                    let (new_config, _) = staged.reconfigure_runtime_config(
                        &client_id,
                        config.clone(),
                        session.config_file_path.as_deref(),
                        session.config_dir.as_deref(),
                        &session.config_search()?,
                    )?;
                    validate_unsaved_native_settings(
                        &session
                            .session_configuration
                            .get_client_configuration(&client_id),
                        &staged.get_client_configuration(&client_id),
                        &saved_terminal,
                    )?;
                    if let Some(new_config) = new_config
                        && session
                            .session_configuration
                            .get_client_configuration(&client_id)
                            .client_settings_changed(&new_config)
                    {
                        changes.push((client_id, new_config));
                    }
                }
                session.session_configuration = staged;
                session.try_propagate_configuration_changes(changes, false)
            })?
            .context("session is unavailable")??;
        }
        if inspected.has_load_plugins {
            let senders = with_session(session_data, |session| session.senders.clone())?
                .context("session is unavailable")?;
            let (reply, receiver) = std::sync::mpsc::channel();
            senders
                .send_to_plugin(PluginInstruction::PluginRequest {
                    request: yinz_types::cli::PluginRequest {
                        operation: yinz_types::cli::PluginOperation::List,
                        target: None,
                        configuration: None,
                        fallback: None,
                        candidates: vec![],
                        caller: None,
                    },
                    client_id: ClientId::NONE,
                    reply,
                })
                .context("query scheduled background plugins")?;
            plugins = Some(receiver);
        }
        // A session theme change can come without a per-client difference.
        with_session_mut(session_data, |session| session.publish_application_theme())?;
        Ok(false)
    });
    let error = match &result {
        Ok(_) => fragment_layout_error(&config, new_problems, session_data),
        Err(error) => {
            log::error!("reconfigure: {error:#}");
            Some(format!("{error:#}"))
        },
    };
    if let (Some(error), Some(completion)) = (error, completion.as_mut()) {
        completion.set_exit_status(1);
        completion.set_error_message(error);
    }
    if let Some(receiver) = plugins {
        complete_plugin_reconfiguration(receiver, completion, Duration::from_secs(30));
    }
    result.unwrap_or(false)
}

fn complete_plugin_reconfiguration(
    receiver: std::sync::mpsc::Receiver<
        std::result::Result<yinz_types::cli::PluginResponse, String>,
    >,
    mut completion: Option<NotificationEnd>,
    timeout: Duration,
) {
    // Keep draining the server queue while the plugin thread works toward its reply.
    global_async_runtime::get_tokio_runtime().spawn_blocking(move || {
        let result = receiver
            .recv_timeout(timeout)
            .context("background plugin scheduling timed out")
            .and_then(|response| response.map_err(|error| anyhow!("{error}")));
        match result {
            Ok(response) => {
                if let Some(completion) = completion.as_mut() {
                    completion.set_stdout_message(format!(
                        "Scheduled plugin state: {}",
                        response
                            .plugins
                            .iter()
                            .map(|plugin| format!("plugin_{} {:?}", plugin.id, plugin.state))
                            .collect::<Vec<_>>()
                            .join(", ")
                    ));
                }
            },
            Err(error) => {
                if let Some(completion) = completion.as_mut() {
                    completion.set_exit_status(1);
                    completion.set_error_message(format!("{error:#}"));
                }
                log::error!("reconfigure: {error:#}");
            },
        }
    });
}

/// `RebindKeys` for one client. A departed client's rebinding applies session-wide, as
/// [`configuration_target`] decides.
pub(super) fn rebind_client_keys(
    client_id: ClientId,
    mut keys_to_rebind: Vec<(InputMode, KeyWithModifier, Vec<Action>)>,
    keys_to_unbind: Vec<(InputMode, KeyWithModifier)>,
    write_config_to_disk: bool,
    session_state: &Arc<RwLock<SessionState>>,
    session_data: &Arc<RwLock<Option<SessionMetaData>>>,
) -> Result<()> {
    reporting_new_layout_problems(session_data, || {
        let Some(target) = configuration_target(
            client_id,
            write_config_to_disk,
            "a key rebinding",
            session_state,
        )?
        else {
            return Ok(());
        };
        with_session(session_data, |session| {
            session.session_configuration.restore_received_actions(
                &target.client_id,
                &mut keys_to_rebind,
                &keys_to_unbind,
            )
        })?;
        if write_config_to_disk {
            return save_rebound_keys(target, keys_to_rebind, keys_to_unbind, session_data);
        }
        // An unsaved change is never save-only: `configuration_target` drops those.
        let Some((new_config, changed)) = with_session_mut(session_data, |session| {
            session.session_configuration.rebind_keys(
                &target.client_id,
                keys_to_rebind,
                keys_to_unbind,
            )
        })?
        else {
            return Ok(());
        };
        if let (Some(config), true) = (new_config, changed) {
            with_session_mut(session_data, |session| {
                session.propagate_configuration_changes(vec![(target.client_id, config)], false)
            })?;
        }
        Ok(())
    })
}

/// A saved `RebindKeys`. The rebinding is worked out on a copy of the session configuration,
/// and what is written is every keybinding the client's runtime config then differs from the
/// saved config by - not only the requested keys - so bindings an earlier unsaved rebinding or
/// preset changed are saved as well, and the file's keybindings equal the client's afterwards.
/// They go to `config.d/yinz-managed.kdl` as per-binding edits; the user's `config.kdl` is not
/// rewritten. Only those keybindings are then marked saved: other unsaved runtime changes stay
/// applied and unsaved, because they are not on disk.
fn save_rebound_keys(
    target: ConfigurationTarget,
    keys_to_rebind: Vec<(InputMode, KeyWithModifier, Vec<Action>)>,
    keys_to_unbind: Vec<(InputMode, KeyWithModifier)>,
    session_data: &Arc<RwLock<Option<SessionMetaData>>>,
) -> Result<()> {
    use yinz_config::editor;
    struct Staged {
        configuration: SessionConfiguration,
        new_config: Option<Config>,
        changed: bool,
        changes: Vec<editor::KeybindingChange>,
        saved: Config,
        fragment: String,
    }
    let Some(staged) = with_session_mut(session_data, |session| -> Result<Staged, String> {
        let mut configuration = session.session_configuration.clone();
        let (new_config, changed) =
            configuration.rebind_keys(&target.client_id, keys_to_rebind, keys_to_unbind);
        let changes = editor::keybinding_changes(
            &configuration.saved_config.keybinds,
            &configuration
                .base_client_configuration(&target.client_id)
                .keybinds,
        );
        // Serialized first: a binding whose action has no config spelling refuses the save
        // here, with the mode, key and action in the reason, before anything changes.
        let patches = editor::keybinding_patches(&changes)?;
        let saved = editor::apply_in(
            &configuration.saved_config,
            &patches,
            configuration.layout_dir().as_deref(),
        )?;
        let fragment = yinz_config::editor::patches_to_kdl(&patches)?.to_string();
        Ok(Staged {
            configuration,
            new_config,
            changed,
            changes,
            saved,
            fragment,
        })
    })?
    else {
        return Ok(());
    };
    let staged = match staged {
        Ok(staged) => staged,
        Err(reason) => {
            Err::<(), _>(anyhow!("{reason}"))
                .context("refusing to save the key rebinding")
                .non_fatal();
            with_session(session_data, |session| {
                session
                    .report_config_write_failure(None, Some(reason.clone()))
                    .non_fatal()
            })?;
            return Err(anyhow!("{reason}"));
        },
    };
    let apply_unsaved = |session: &mut SessionMetaData, configuration: SessionConfiguration| {
        session.session_configuration = configuration;
        if let (Some(new_config), true) = (staged.new_config.clone(), staged.changed) {
            session.propagate_configuration_changes(vec![(target.client_id, new_config)], false);
        }
    };
    if staged.changes.is_empty() {
        // The saved keybindings already are the client's: there is nothing to write.
        if !target.save_only {
            with_session_mut(session_data, |session| {
                apply_unsaved(session, staged.configuration)
            })?;
        }
        return Ok(());
    }
    match write_managed_config_fragment(session_data, &staged.fragment)? {
        Ok(_) => {
            with_session_mut(session_data, |session| {
                if !target.save_only {
                    session.session_configuration = staged.configuration;
                }
                session.commit_saved_rebind(
                    staged.saved,
                    &staged.changes,
                    (!target.save_only).then_some(target.client_id),
                )
            })?
            .transpose()?;
            Ok(())
        },
        Err((file_path, reason, _)) => {
            with_session(session_data, |session| {
                session
                    .report_config_write_failure(file_path, Some(reason.clone()))
                    .non_fatal()
            })?;
            // As with any failed fragment save, the change stays applied, unsaved.
            if !target.save_only {
                with_session_mut(session_data, |session| {
                    apply_unsaved(session, staged.configuration)
                })?;
            }
            Err(anyhow!("{reason}"))
        },
    }
}

/// One canonical form for bindings held in maps and received as lists: no empty modes, and the
/// key's own equality, which reads `G` as Shift g.
fn keybinds_by_slot(
    keybinds: &yinz_types::data::KeybindsVec,
) -> HashMap<(InputMode, &KeyWithModifier), &[Action]> {
    keybinds
        .iter()
        .flat_map(|(mode, bindings)| {
            bindings
                .iter()
                .map(move |(key, actions)| ((*mode, key), actions.as_slice()))
        })
        .collect()
}

/// The plugin wire drops some native-only action metadata and what JSON cannot carry, and a plugin
/// with an older SDK receives `NoOp` for an action that it does not know. Actions that differ only
/// there are the same binding to a plugin.
fn same_actions(
    ours: &[Action],
    theirs: &[Action],
    withheld: &[yinz_types::input::actions::ActionKind],
) -> bool {
    let wire = |action: &Action| serde_json::to_value(action.for_plugin_event());
    let without_field = |action: &Action| action.without_unresolved_layout().map(|a| wire(&a));
    ours == theirs
        || (ours.len() == theirs.len()
            && ours
                .iter()
                .zip(theirs)
                .all(|(ours, theirs)| match (wire(ours), wire(theirs)) {
                    _ if *theirs == Action::NoOp
                        && yinz_plugin_protocol::action_is_withheld(ours, withheld) =>
                    {
                        true
                    },
                    (Ok(wired), Ok(theirs)) => {
                        wired == theirs
                            || without_field(ours)
                                .is_some_and(|ours| ours.is_ok_and(|o| o == theirs))
                    },
                    _ => false,
                }))
}

/// The loader can find a layout in another folder than the save did: a later drop-in may
/// configure one. Where the disk's binding names the same layouts, it is what every client gets.
fn take_loaded_layouts(
    saved: &mut Keybinds,
    changes: &[yinz_config::editor::KeybindingChange],
    disk: &Keybinds,
) {
    /// The layout that `action` names, and whether it is known to follow the default one.
    fn layout(action: &Action) -> Option<(&Path, bool)> {
        match action {
            Action::NewTab { layout_source, .. } => layout_source.as_deref().map(|it| (it, false)),
            Action::OverrideLayout {
                layout_source: Some(source),
                ..
            } => Some((&source.reference.layout, source.is_default)),
            _ => action.unresolved_layout().map(|it| (it, false)),
        }
    }
    let same_line = |ours: &Action, theirs: &Action| match (ours, theirs) {
        (Action::NewTab { .. }, Action::NewTab { .. })
        | (Action::OverrideLayout { .. }, Action::OverrideLayout { .. }) => {
            match (layout(ours), layout(theirs)) {
                // The loader knows the default layout better than the save did.
                (Some((_, true)), Some((_, true))) => true,
                // A default that did not load is recorded by its name alone.
                (ours, theirs) => ours.map(|it| it.0) == theirs.map(|it| it.0),
            }
        },
        _ => ours == theirs,
    };
    for change in changes {
        let read = disk.get_actions_for_key_in_mode(&change.mode, &change.key);
        let slot = saved
            .0
            .get_mut(&change.mode)
            .and_then(|keys| keys.get_mut(&change.key));
        if let (Some(ours), Some(theirs)) = (slot, read)
            && ours.len() == theirs.len()
            && ours.iter().zip(theirs).all(|(a, b)| same_line(a, b))
        {
            ours.clone_from(theirs);
        }
    }
}

struct GuardedSave {
    changes: Vec<yinz_config::editor::KeybindingChange>,
    saved: Config,
    fragment: String,
}

impl SessionMetaData {
    /// Why the client's live state is not the one a guarded rebinding was planned from.
    fn expected_bindings_conflict(
        &self,
        client_id: ClientId,
        expected: &yinz_types::data::ExpectedBindings,
        withheld: &[yinz_types::input::actions::ActionKind],
    ) -> Option<&'static str> {
        let configuration = &self.session_configuration;
        if expected.session_name.as_ref() != Some(&self.senders.session.current()) {
            return Some("the session was renamed");
        }
        let base_mode = configuration.get_client_default_input_mode(&client_id);
        let mode = self.current_input_modes.get(&client_id).copied();
        if expected.mode != mode.unwrap_or(base_mode) {
            return Some("the input mode changed");
        }
        if expected.base_mode.unwrap_or_default() != base_mode {
            return Some("the default input mode changed");
        }
        if expected.kitty_keyboard.unwrap_or(false) != self.keyboard_capability(client_id) {
            return Some("the keyboard's capabilities changed");
        }
        let live = configuration
            .with_plugin_defaults(configuration.get_client_configuration(&client_id))
            .keybinds
            .to_keybinds_vec();
        let (live, expected) = (
            keybinds_by_slot(&live),
            keybinds_by_slot(&expected.keybinds),
        );
        let same = live.len() == expected.len()
            && live.iter().all(|(slot, actions)| {
                expected
                    .get(slot)
                    .is_some_and(|expected| same_actions(actions, expected, withheld))
            });
        (!same).then_some("the key bindings changed")
    }

    /// Check a guarded rebinding and make it live, all under the caller's session lock. `Err`
    /// is the reason for a conflict, which changed nothing.
    fn apply_guarded_rebind(
        &mut self,
        peers: &[ClientId],
        client_id: ClientId,
        rebind: yinz_bus::server_instruction::GuardedRebind,
    ) -> Result<Option<GuardedSave>, String> {
        use yinz_config::editor;
        use yinz_types::input::keybinds::can_leave_locked;

        if let Some(reason) =
            self.expected_bindings_conflict(client_id, &rebind.expected, &rebind.withheld_actions)
        {
            return Err(reason.into());
        }
        let yinz_bus::server_instruction::GuardedRebind {
            mut keys_to_rebind,
            keys_to_unbind,
            write_config_to_disk,
            ..
        } = rebind;
        self.session_configuration.restore_received_actions(
            &client_id,
            &mut keys_to_rebind,
            &keys_to_unbind,
        );
        // Editor overrides and plugin defaults sit above the client's own bindings. One on an
        // edited slot would hide the edit or refill a cleared key.
        let mut edited: HashMap<(InputMode, KeyWithModifier), Option<Vec<Action>>> = keys_to_unbind
            .iter()
            .map(|(mode, key)| ((*mode, key.clone()), None))
            .collect();
        edited.extend(
            keys_to_rebind
                .iter()
                .map(|(mode, key, actions)| ((*mode, key.clone()), Some(actions.clone()))),
        );
        let slots = |configuration: &SessionConfiguration| {
            let own = configuration.base_client_configuration(&client_id);
            let effective = configuration
                .with_plugin_defaults(configuration.get_client_configuration(&client_id));
            let find = |config: &Config, (mode, key): &(InputMode, KeyWithModifier)| {
                config
                    .keybinds
                    .get_actions_for_key_in_mode(mode, key)
                    .cloned()
            };
            edited
                .keys()
                .map(|slot| (slot.clone(), (find(&own, slot), find(&effective, slot))))
                .collect::<Vec<_>>()
        };
        let masked = |(_, key): &(InputMode, KeyWithModifier)| {
            format!("{key} is set by a session override or a plugin default")
        };
        for (slot, (own, effective)) in slots(&self.session_configuration) {
            if own != effective {
                return Err(masked(&slot));
            }
        }
        let mut staged = self.session_configuration.clone();
        let (new_config, changed) = staged.rebind_keys(&client_id, keys_to_rebind, keys_to_unbind);
        for (slot, (_, effective)) in slots(&staged) {
            if effective != edited[&slot] {
                return Err(masked(&slot));
            }
        }
        let save = if write_config_to_disk {
            let changes = editor::keybinding_changes(
                &staged.saved_config.keybinds,
                &staged.base_client_configuration(&client_id).keybinds,
            );
            let patches = editor::keybinding_patches(&changes)?;
            let saved = editor::apply_in(
                &staged.saved_config,
                &patches,
                staged.layout_dir().as_deref(),
            )?;
            if !peers.is_empty() && !changes.is_empty() {
                fn bindings(
                    keys: &Keybinds,
                ) -> impl Iterator<Item = (InputMode, &KeyWithModifier, &[Action])>
                {
                    keys.0.iter().flat_map(|(&mode, keys)| {
                        keys.iter()
                            .map(move |(key, actions)| (mode, key, actions.as_slice()))
                    })
                }

                // A save includes earlier unsaved edits and overlays those slots on each peer.
                let mut preview = staged.clone();
                preview.commit_saved_keybinds(saved.clone(), &changes);
                let name = self.senders.session.current();
                for &peer in peers {
                    let live = self
                        .current_input_modes
                        .get(&peer)
                        .copied()
                        .unwrap_or_else(|| staged.get_client_default_input_mode(&peer));
                    let kitty = self.keyboard_capability(peer);
                    let old = staged.get_client_keybinds(&peer);
                    let new = bindings(preview.get_client_keybinds(&peer));
                    // A peer can queue an entry during the write. Only post-save exits count.
                    let pending = bindings(old).filter(|(mode, _, _)| *mode != InputMode::Locked);
                    if !can_leave_locked(new.chain(pending), live, kitty, Some(&name))
                        && can_leave_locked(bindings(old), live, kitty, Some(&name))
                    {
                        return Err("another client would have no key to leave Locked mode".into());
                    }
                }
            }
            let fragment = editor::patches_to_kdl(&patches)?.to_string();
            Some(GuardedSave {
                changes,
                saved,
                fragment,
            })
        } else {
            None
        };
        self.session_configuration = staged;
        if let (Some(config), true) = (new_config, changed) {
            self.propagate_configuration_changes(vec![(client_id, config)], false);
        }
        Ok(save)
    }

    /// Mark the bindings a save wrote as saved and tell the threads.
    fn commit_saved_rebind(
        &mut self,
        mut saved: Config,
        saved_changes: &[yinz_config::editor::KeybindingChange],
        requester: Option<ClientId>,
    ) -> Result<()> {
        let disk = self.disk_source().observe();
        if let Some(view) = &disk.1 {
            take_loaded_layouts(&mut saved.keybinds, saved_changes, &view.resolved.keybinds);
        }
        let mut changes = self
            .session_configuration
            .commit_saved_keybinds(saved, saved_changes);
        // The requester's runtime config may already hold the bindings, so the commit does not
        // report it, but its screen and plugins have not heard of the save.
        if let Some(client_id) = requester
            && !changes.iter().any(|(id, _)| *id == client_id)
        {
            changes.push((
                client_id,
                self.session_configuration
                    .get_client_configuration(&client_id),
            ));
        }
        let mut state = self.session_configuration.clone();
        Self::account_editor_save(&mut state, disk);
        self.session_configuration = state;
        self.try_propagate_configuration_changes(changes, true)
    }
}

#[cfg(test)]
thread_local! {
    /// Runs between a guarded save's write and its commit.
    static AFTER_GUARDED_WRITE: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
}

/// `RebindKeysGuarded`. The expected bindings are compared once, under the lock that makes the
/// change live: a mode change on another thread is ordered wholly before or after it. The save
/// follows without the lock and cannot turn into a conflict.
pub(super) fn rebind_client_keys_guarded(
    client_id: ClientId,
    rebind: yinz_bus::server_instruction::GuardedRebind,
    session_state: &Arc<RwLock<SessionState>>,
    session_data: &Arc<RwLock<Option<SessionMetaData>>>,
) -> Result<yinz_types::data::RebindOutcome> {
    reporting_new_layout_problems(session_data, || {
        use yinz_types::data::RebindOutcome;

        let conflict = |reason: String| Ok(RebindOutcome::Conflict { reason });
        // Clients leave on this thread, so the answer holds for the rest of the request.
        let peers = {
            let state = session_state
                .read()
                .to_anyhow()
                .context("failed to read which clients are attached")?;
            if !state.is_interactive(&client_id) {
                return conflict("the client is no longer attached".into());
            }
            state
                .interactive_client_ids()
                .into_iter()
                .filter(|id| *id != client_id && state.is_interactive(id))
                .collect::<Vec<_>>()
        };
        let applied = with_session_mut(session_data, |session| {
            session.apply_guarded_rebind(&peers, client_id, rebind)
        })?
        .context("session is unavailable")?;
        let save = match applied {
            Err(reason) => return conflict(reason),
            Ok(None) => return Ok(RebindOutcome::Applied),
            Ok(Some(save)) => save,
        };
        if save.changes.is_empty() {
            return Ok(RebindOutcome::Saved);
        }
        let written = write_managed_config_fragment(session_data, &save.fragment)
            .unwrap_or_else(|error| Err((None, format!("{error:#}"), WriteFailureKind::OutputIo)));
        #[cfg(test)]
        if let Some(hook) = AFTER_GUARDED_WRITE.take() {
            hook();
        }
        match written {
            Ok(_) => {
                // The file is written whatever happens to the delivery.
                with_session_mut(session_data, |session| {
                    session.commit_saved_rebind(save.saved, &save.changes, Some(client_id))
                })
                .and_then(|committed| committed.transpose())
                .context("marking the saved key rebinding")
                .map(drop)
                .non_fatal();
                Ok(RebindOutcome::Saved)
            },
            Err((file_path, reason, _)) => {
                with_session(session_data, |session| {
                    session
                        .report_config_write_failure(file_path.clone(), Some(reason.clone()))
                        .non_fatal()
                })
                .map(drop)
                .non_fatal();
                Ok(RebindOutcome::AppliedNotSaved { file_path, reason })
            },
        }
    })
}

pub(super) async fn report_changes_in_config_file(
    config_file_path: PathBuf,
    dirs: ConfigWatchDirs,
    seed: Option<DiskConfigObservation>,
    to_server: SenderWithContext<ServerInstruction>,
) {
    dirs.watch_seeded(config_file_path, seed, move |new_config| {
        let to_server = to_server.clone();
        async move {
            let (reply, mut delivery) = tokio::sync::mpsc::unbounded_channel();
            if to_server
                .send(ServerInstruction::ConfigWrittenToDisk {
                    change: new_config,
                    reply,
                })
                .is_err()
            {
                return DiskConfigDelivery::Stop;
            }
            delivery.recv().await.unwrap_or(DiskConfigDelivery::Stop)
        }
    })
    .await;
}

/// Stage the theme change without touching live state; only a successful write may be applied.
#[cfg(test)]
fn save_palette_theme(
    configuration: &SessionConfiguration,
    client: ClientId,
    name: &str,
    config_file_path: Option<&Path>,
    config_dir: Option<&Path>,
    cancelled: &std::sync::atomic::AtomicBool,
) -> Result<Config> {
    let current = configuration.get_client_configuration(&client);
    let fragment = theme_fragment(&current, name)?;
    let mut staged = configuration.clone();
    let (config, _) = staged
        .reconfigure_runtime_config(
            &client,
            fragment.clone(),
            config_file_path,
            config_dir,
            &yinz_runtime::ConfigSearch::empty(),
        )
        .context("validating theme configuration")?;
    let config = config.context("theme configuration is unavailable")?;
    let dir = yinz_runtime::home::get_config_overlay_dir(
        config_dir
            .map(Path::to_path_buf)
            .or_else(|| yinz_runtime::ConfigSearch::empty().find_default_config_dir()),
    )
    .context("no config directory to save the theme in")?;
    if cancelled.load(std::sync::atomic::Ordering::Acquire) {
        return Err(anyhow!("Theme selection was cancelled"));
    }
    Config::try_write_managed_fragment_guarded(&dir, &fragment, || {
        if cancelled.load(std::sync::atomic::Ordering::Acquire) {
            Err("Theme selection was cancelled".into())
        } else {
            Ok(())
        }
    })
    .map_err(|error| anyhow!("{error}"))
    .context("saving theme")?;
    Ok(config)
}

fn theme_fragment(config: &Config, name: &str) -> Result<String> {
    if config.themes.get_theme(name).is_none() {
        return Err(anyhow!("Theme '{name}' is no longer available"));
    }
    let options = yinz_types::input::options::Options {
        theme: Some(name.into()),
        theme_dark: config.options.theme_dark.as_ref().map(|_| name.into()),
        theme_light: config.options.theme_light.as_ref().map(|_| name.into()),
        ..Default::default()
    };
    Ok(yinz_config::kdl::options::to_kdl(&options, false)
        .into_iter()
        .map(|node| node.to_string())
        .collect::<Vec<_>>()
        .join("\n"))
}

type WriteResult<T = ManagedConfigRevision> =
    std::result::Result<T, (Option<PathBuf>, String, WriteFailureKind)>;

/// Merge `fragment` into the session's `config.d/yinz-managed.kdl`. The inner `Err` is the
/// file, when one was reached, and why the write failed; the outer one is an unavailable
/// session.
///
/// A session without a config dir (one started with only `--config <file>`) saves into the
/// conventional config dir, creating the home one when none exists: that is where the loader
/// and the watcher look for `config.d`, so the save survives a restart. The folder beside the
/// `--config` file is never read for drop-ins.
fn write_managed_config_fragment(
    session_data: &Arc<RwLock<Option<SessionMetaData>>>,
    fragment: &str,
) -> Result<WriteResult> {
    let (config_dir, search) = with_session(session_data, |session| {
        (session.config_dir.clone(), session.config_search())
    })?
    .context("session is unavailable")?;
    let search = search?;
    Ok(write_fragment_in_config_dir(
        config_dir,
        || search.find_or_create_default_config_dir(),
        fragment,
    ))
}

/// Shown, cut to one line, by the plugin that asked for the save, so it says what to do.
const NO_CONFIG_DIR_REASON: &str = "no config directory; start Yinz with --config-dir";

/// Merge `fragment` into `config.d/yinz-managed.kdl` of `config_dir`, or of `default_dir()`
/// when the session has none. `default_dir` is only called then.
fn write_fragment_in_config_dir(
    config_dir: Option<PathBuf>,
    default_dir: impl FnOnce() -> Option<PathBuf>,
    fragment: &str,
) -> WriteResult {
    match yinz_runtime::home::get_config_overlay_dir(config_dir.or_else(default_dir)) {
        Some(dir) => Config::write_managed_fragment_typed(&dir, fragment)
            .map(|(_, revision)| revision)
            .map_err(|e| {
                log::error!("Failed to persist the config fragment: {}", e);
                (
                    Some(dir.join(yinz_config::config::MANAGED_CONFIG_FILE_NAME)),
                    e.to_string(),
                    e.kind,
                )
            }),
        None => {
            log::error!("Failed to persist the config fragment: {NO_CONFIG_DIR_REASON}");
            Err((
                None,
                NO_CONFIG_DIR_REASON.to_owned(),
                WriteFailureKind::OutputIo,
            ))
        },
    }
}

fn save_startup_axes(
    fragment: &str,
    session_data: &Arc<RwLock<Option<SessionMetaData>>>,
) -> Result<()> {
    match write_managed_config_fragment(session_data, fragment)? {
        Ok(revision) => {
            with_session_mut(session_data, |session| {
                session.session_configuration.startup_axes_save = Some(revision);
            })?;
            Ok(())
        },
        Err((path, reason, _)) => {
            with_session(session_data, |session| {
                session
                    .report_config_write_failure(path, Some(reason.clone()))
                    .non_fatal()
            })?;
            Err(anyhow!("{reason}"))
        },
    }
}

struct PendingSave {
    writer_tabs: WriterTabs,
    client: ClientId,
    candidate: Config,
    source: Config,
    force_writer: bool,
    changed: bool,
    staged: SessionConfiguration,
    apply_on_failure: bool,
}

enum OverlayDelivery {
    Shared,
    SharedIfSameTabs {
        missing: HashSet<String>,
        failed_replays: HashSet<ClientId>,
    },
    // Replay already applied explicit aliases to the shared map. Take only the
    // validated tabs and their dependencies, even when the client needs an update.
    ClientTabsOnly,
}

impl OverlayDelivery {
    fn recover_shared_aliases(
        &mut self,
        shared: &mut Config,
        changes: &[thread_bus::ThreadConfigChange],
        writer: ClientId,
        state: &SessionConfiguration,
    ) {
        let Self::SharedIfSameTabs {
            missing,
            failed_replays,
        } = self
        else {
            return;
        };
        let mut dependencies: Vec<_> = shared
            .overlay_tab_plugins
            .iter()
            .flatten()
            .map(|tab| &tab.location)
            .filter(|name| missing.contains(*name))
            .collect();
        if dependencies.is_empty() {
            return;
        }
        dependencies.retain(|name| !shared.plugins.aliases.contains_key(*name));

        // Detection takes the first map and the screen retains the last. Choose
        // once, excluding failed replays even when a layer changed other settings.
        // A save-only or unchanged writer may be absent from the delivery batch.
        let absent_writer = (!changes.iter().any(|change| change.client_id == writer))
            .then(|| state.get_client_configuration(&writer));
        let mut sources: Vec<_> = changes
            .iter()
            .filter(|change| !failed_replays.contains(&change.client_id))
            .map(|change| (Some(change.client_id), &change.config))
            .chain(absent_writer.as_ref().map(|config| (None, config)))
            .collect();
        // Prefer matching declarations, then break ties by recipient ID.
        let incomplete = |source: &Config| {
            dependencies
                .iter()
                .any(|name| !source.plugins.aliases.contains_key(*name))
        };
        sources.sort_unstable_by_key(|(id, source)| {
            (
                source.overlay_tab_plugins != shared.overlay_tab_plugins,
                incomplete(source),
                id.is_none(),
                *id,
            )
        });

        // The fragment omitted tabs. Even a client with grouping disabled
        // can supply an edited alias for the active group. A literal URL may
        // resolve without that alias, so fill the holes before validating.
        for (_, source) in &sources {
            if incomplete(source) {
                continue;
            }
            for &name in &dependencies {
                shared
                    .plugins
                    .aliases
                    .insert(name.clone(), source.plugins.aliases[name].clone());
            }
            if shared.resolved_overlay_tab_plugins().is_ok() {
                *self = Self::Shared;
                return;
            }
            for &name in &dependencies {
                shared.plugins.aliases.remove(name);
            }
        }

        // No source could supply the active group without a collision.
        // Restore only the fallback group's dependencies on the original map.
        let Some(&(_, fallback)) = sources.first() else {
            return;
        };
        copy_overlay(shared, fallback);
        *self = Self::Shared;
    }

    fn apply(&self, payload: &mut Config, client: &mut Config) {
        match self {
            Self::Shared => return,
            Self::SharedIfSameTabs { .. } => {
                if payload.overlay_tab_plugins == client.overlay_tab_plugins
                    && payload.resolved_overlay_tab_plugins().is_ok()
                {
                    return;
                }
                restore_overlay_aliases(payload, client);
            },
            Self::ClientTabsOnly => restore_overlay_aliases(payload, client),
        }
        payload.overlay_tab_plugins = client.overlay_tab_plugins.take();
        payload.overlay_tab_fallback = client.overlay_tab_fallback.take();
    }
}

enum SaveScope {
    Runners,
    Settings,
    Mixed {
        shared: Box<Config>,
        overlays: OverlayDelivery,
    },
    MixedFallback,
    MixedWithPriorSettings,
}

fn update_new_saved_config(
    session: &mut SessionMetaData,
    save: PendingSave,
    definitions: PluginRunners,
    scope: SaveScope,
    written: WriteResult<(Instant, Option<DiskConfigObservation>)>,
) -> Result<()> {
    let PendingSave {
        client,
        mut candidate,
        source,
        force_writer,
        changed,
        staged,
        apply_on_failure,
        ..
    } = save;
    let (started, observed) = match written {
        Ok(view) => view,
        Err((path, mut cause, kind)) => {
            // A successful save reconciles or replaces the other clients' settings.
            // An I/O fallback installs just the targeted edit, like an unsaved request.
            let mut fallback =
                (apply_on_failure && kind != WriteFailureKind::Validation).then_some(staged);
            if let Some(candidate) = &mut fallback
                && let Err(error) = candidate.validate_shared_tabs(&session.session_configuration)
            {
                cause = format!("{cause}. {error:#}");
                fallback = None;
            }
            let mixed = !definitions.is_empty() && !matches!(scope, SaveScope::Runners);
            let outcome = match &fallback {
                None => "Changes refused. Session settings unchanged.".to_owned(),
                Some(staged) if mixed => {
                    let settings = if !changed {
                        "Client settings unchanged.".to_owned()
                    } else if client == ClientId::NONE {
                        "Session settings changed.".to_owned()
                    } else {
                        format!("Settings changed for client {client} (reconfiguration target).")
                    };
                    // A single target can still change shared focus. Screen delivery is best effort.
                    let focus = if changed && candidate.options.mirror_session == Some(true) {
                        " Session mirroring may move all clients to the same tab and pane."
                    } else {
                        ""
                    };
                    let names: Vec<_> = staged
                        .runners
                        .iter()
                        .filter(|(name, runner)| {
                            session.session_configuration.runners.get(*name) != Some(*runner)
                        })
                        .map(|(name, _)| name.as_str())
                        .collect();
                    let runners = if names.is_empty() {
                        "Session runners unchanged.".to_owned()
                    } else {
                        format!("Session runners changed ({}).", names.join(", "))
                    };
                    format!("Changes not saved. {settings}{focus} {runners}")
                },
                Some(_) => "Changes applied to the session but not saved.".to_owned(),
            };
            let reason = format!("{outcome} {cause}");
            // Keep the failure notice first in the FIFO. A disconnected recipient must
            // not suppress a valid fallback or mask a failed registry publication.
            let notice = session.report_config_write_failure(path, Some(reason.clone()));
            if let Some(staged) = fallback {
                session.session_configuration = staged;
                session
                    .try_propagate_configuration_changes(
                        changed.then_some((client, candidate)).into_iter().collect(),
                        false,
                    )
                    .with_context(|| {
                        if mixed {
                            format!("Delivery to the plugin thread failed. {reason}")
                        } else {
                            format!("Session settings updated but not saved. Delivery to the plugin thread failed. {cause}")
                        }
                    })?;
            }
            notice
                .with_context(|| format!("{reason} Could not notify plugins of the failed save"))?;
            bail!("{reason}");
        },
    };
    let state = &mut session.session_configuration;
    state.last_disk_check = Some(started);
    let previous = state.saved_config.plugin_runners.clone();
    // Only explicitly saved names supersede runtime overrides. Other changes on disk
    // are reconciled against the independently composed last good observation.
    let mut saved = previous.clone();
    let only = matches!(scope, SaveScope::Runners);
    for (name, definition) in definitions {
        state.pending_runner_saves.insert(
            name.clone(),
            PendingRunnerSave {
                written: definition.clone(),
                superseded: false,
            },
        );
        saved.insert(name, definition);
    }
    let mut runner_echo = false;
    let mut mixed_saved = None;
    if let Some(observation) = observed {
        state.runner_main = Some(observation.main_revision);
        let view = observation.resolved;
        runner_echo = matches!(scope, SaveScope::Mixed { .. } | SaveScope::MixedFallback);
        if matches!(scope, SaveScope::Mixed { .. }) {
            mixed_saved = Some(view.clone());
        }
        state.reconcile_disk_runners(&view.plugin_runners, &mut candidate.plugin_runners);
        saved.clone_from(&view.plugin_runners);
        if matches!(scope, SaveScope::MixedWithPriorSettings) {
            // Reconciliation advanced only the runners in disk_view. A different
            // settled shell or other settings will still require a full reload.
            runner_echo = true;
        } else if !only {
            // The candidate may include client overrides. A disk remainder
            // already accounted for still permits a runner-only reload. An
            // independent edit absent from both views needs full delivery.
            if runner_echo
                || SessionConfiguration::same_disk_settings(&candidate, &view)
                || state
                    .disk_view
                    .as_ref()
                    .is_some_and(|old| SessionConfiguration::same_disk_settings(old, &view))
            {
                state.set_disk_view(Some(view));
            } else {
                state.disk_view = None;
                state.runner_only_baseline = Some(saved.clone());
            }
        }
    }
    state.set_application_theme_source(source);
    let mut changes = if only {
        state.install_runners(candidate.plugin_runners);
        state.runner_echo = true;
        vec![]
    } else {
        state.pending_editor_reload = None;
        let changes = if let Some(disk) = mixed_saved {
            state.commit_mixed_save(disk, candidate, staged.runtime_config)
        } else {
            state.change_saved_config(candidate)
        };
        state.runner_echo = runner_echo;
        changes
    };
    state.saved_config.plugin_runners = saved;
    if force_writer && !changes.iter().any(|(id, _)| *id == client) {
        changes.push((client, state.get_client_configuration(&client)));
    }
    let mut changes: Vec<_> = changes
        .into_iter()
        .map(thread_bus::ThreadConfigChange::from)
        .collect();
    if let SaveScope::Mixed {
        mut shared,
        mut overlays,
    } = scope
    {
        // Even an unchanged writer can replace a departed peer's shared defaults.
        // Compose its validated tabs with only their dependencies before deciding
        // whether the shared settings need a delivery.
        let has_client_changes = !changes.is_empty();
        if !has_client_changes {
            changes.push((client, state.get_client_configuration(&client)).into());
        }
        overlays.recover_shared_aliases(&mut shared, &changes, client, state);
        changes.retain_mut(|change| {
            let config = &mut change.config;
            // Merge only for delivery. Keep the saved and live client bases
            // intact, including private bindings and attachment fallbacks.
            let mut payload = (*shared).clone();
            payload.keybinds = std::mem::take(&mut config.keybinds);
            payload.plugin_runners = std::mem::take(&mut config.plugin_runners);
            payload.options.mouse_mode = config.options.mouse_mode;
            payload.options.default_mode = config.options.default_mode;
            // Keep shared simplified_ui for the palette, tabs and subsequent saves.
            // ThreadConfigChange already carries the recipient's mode preference.
            payload.ui.pane_frames.hide_session_name = config.ui.pane_frames.hide_session_name;
            payload.background_plugins = std::mem::take(&mut config.background_plugins);
            overlays.apply(&mut payload, config);
            *config = payload;
            has_client_changes || shared_settings_changed(&state.thread_config, config)
        });
    }
    let acknowledge = changes.is_empty() && previous != state.saved_config.plugin_runners;
    session
        .try_propagate_configuration_changes(changes, true)
        .context(
            "Changes saved and session settings updated. Delivery to the plugin thread failed",
        )?;
    if acknowledge {
        session.written_event(client);
    }
    Ok(())
}

#[cfg(test)]
#[path = "unit/session_reconfigure_tests.rs"]
mod session_reconfigure_tests;
#[cfg(test)]
#[path = "unit/session_state_tests.rs"]
mod session_state_tests;
#[cfg(test)]
#[path = "unit/session_teardown_tests.rs"]
mod session_teardown_tests;
