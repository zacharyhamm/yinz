//! The default text size of tiled and floating plugin panes, resolved with the host's plugin directories.
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use yinz_config::config::PluginTextSizes;
use yinz_config::kdl::plugin_text_sizes::{resolve, ResolvedPluginTextSizes};
use yinz_runtime::errors::prelude::*;
use yinz_types::input::layout::{Run, RunPluginLocation, RunPluginOrAlias};
use yinz_types::input::plugins::{PluginAliases, PluginTag};
use yinz_types::structured_render::TextScale;

use super::{Screen, ScreenCore};
use crate::panes::PaneId;

/// The declared entries and what they resolved to last. The filesystem is read only by
/// `ScreenCore::resolve_plugin_text_sizes`, never while rendering.
#[derive(Default)]
pub(super) struct PluginTextDefaults {
    pub(super) declared: PluginTextSizes,
    resolved: ResolvedPluginTextSizes,
    logged: Vec<String>,
}

impl PluginTextDefaults {
    /// The entries at startup. The host publishes its directories before it loads a plugin, and
    /// only then is it known what stays unresolved, so nothing is logged here.
    pub(super) fn new(declared: PluginTextSizes, aliases: &PluginAliases) -> Self {
        let mut defaults = Self {
            declared,
            ..Default::default()
        };
        defaults.resolve(aliases, &[]);
        defaults
    }

    fn resolve(&mut self, aliases: &PluginAliases, directories: &[PathBuf]) -> bool {
        let resolved = resolve(
            &self.declared,
            aliases,
            directories.iter().map(PathBuf::as_path),
        );
        let changed = self.resolved.sizes != resolved.sizes;
        self.resolved = resolved;
        changed
    }
}

/// The location of the builtin bar that `run` launched.
fn builtin_bar(run: &Option<Run>) -> Option<&RunPluginLocation> {
    let Some(Run::Plugin(plugin)) = run else {
        return None;
    };
    if !plugin.presentation().bar() {
        return None;
    }
    match plugin {
        RunPluginOrAlias::RunPlugin(run) => Some(&run.location),
        RunPluginOrAlias::Alias(alias) => alias.run_plugin.as_ref().map(|run| &run.location),
    }
}

impl Screen {
    pub(super) fn set_plugin_search_directories(
        &mut self,
        directories: Vec<PathBuf>,
    ) -> Result<()> {
        self.core.plugin_search_directories = directories;
        if self.core.resolve_plugin_text_sizes() {
            self.render()
                .context("render the plugins' new default text sizes")?;
        }
        Ok(())
    }
}

impl ScreenCore {
    /// Look the entries up again, after the entries, the aliases or the plugin directories
    /// changed. A reload delivers them in either order, so each arrival resolves again.
    /// Returns whether any default changed.
    pub(super) fn resolve_plugin_text_sizes(&mut self) -> bool {
        let defaults = &mut self.plugin_text_sizes;
        let changed = defaults.resolve(&self.plugin_aliases, &self.plugin_search_directories);
        if defaults.logged != defaults.resolved.warnings {
            defaults.logged.clone_from(&defaults.resolved.warnings);
            for warning in &defaults.logged {
                log::warn!("{warning}");
            }
        }
        changed
    }

    /// The builtin tab, status and compact bars of every tab.
    pub(super) fn bars(&self) -> HashSet<PaneId> {
        self.tabs
            .values()
            .flat_map(|tab| {
                tab.get_plugin_ids()
                    .into_iter()
                    .map(PaneId::Plugin)
                    .filter(|id| {
                        tab.get_pane_with_id(*id)
                            .and_then(|pane| builtin_bar(pane.invoked_with()))
                            .is_some()
                    })
            })
            .collect()
    }

    /// The text size of the builtin tab bar, which pane titles and the other bars follow. Without
    /// an entry it is compact in windows that place the rows of a bar themselves.
    pub(super) fn tab_bar_scale(&self) -> TextScale {
        self.plugin_text_sizes
            .resolved
            .sizes
            .get(&RunPluginLocation::Yinz(PluginTag::new("tab-bar")))
            .map_or(TextScale::COMPACT, |size| size.scale())
    }

    /// Whether an entry names this bar itself, so that it does not follow the tab bar.
    pub(super) fn bar_size_is_set(&self, bar: PaneId) -> bool {
        self.tabs
            .values()
            .find_map(|tab| tab.get_pane_with_id(bar))
            .and_then(|pane| builtin_bar(pane.invoked_with()))
            .is_some_and(|location| self.plugin_text_sizes.resolved.sizes.contains_key(location))
    }

    /// The text size of every plugin pane that has other text than normal unless its viewer chose
    /// otherwise.
    pub(super) fn default_text_scales(&self) -> HashMap<PaneId, TextScale> {
        let sizes = &self.plugin_text_sizes.resolved.sizes;
        if sizes.values().all(|size| size.scale() == TextScale::NORMAL) {
            return HashMap::new();
        }
        let scale_of = |location: &RunPluginLocation| {
            let scale = sizes.get(location)?.scale();
            (scale != TextScale::NORMAL).then_some(scale)
        };
        self.tabs
            .values()
            .flat_map(|tab| {
                tab.get_plugin_ids()
                    .into_iter()
                    .filter_map(move |id| Some((id, tab.get_pane_with_id(PaneId::Plugin(id))?)))
            })
            .filter_map(|(id, pane)| {
                // The host publishes which manifest a file location selected.
                let scale = if let Some(manifest) = self.manifest_identities.get(&id) {
                    scale_of(&RunPluginLocation::File(manifest.clone()))
                } else {
                    match pane.invoked_with() {
                        Some(Run::Plugin(RunPluginOrAlias::RunPlugin(run))) => {
                            scale_of(&run.location)
                        },
                        Some(Run::Plugin(RunPluginOrAlias::Alias(alias))) => alias
                            .run_plugin
                            .as_ref()
                            .and_then(|run| scale_of(&run.location)),
                        _ => None,
                    }
                };
                Some((PaneId::Plugin(id), scale?))
            })
            .collect()
    }
}
