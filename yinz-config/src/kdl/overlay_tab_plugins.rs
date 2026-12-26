use super::*;
use crate::config::OverlayTabFallback;
use crate::kdl_parsing_error;
use yinz_types::pane_tabs::PaneTabDescriptor;

pub(super) fn from_kdl(block: &KdlNode) -> Result<Vec<PaneTabDescriptor>, ConfigError> {
    if !block.entries().is_empty() {
        return Err(kdl_parsing_error!(
            "overlay_tab_plugins accepts only child entries".to_owned(),
            block
        ));
    }
    let children = block.children().ok_or_else(|| {
        kdl_parsing_error!("overlay_tab_plugins requires a block".to_owned(), block)
    })?;
    children
        .nodes()
        .iter()
        .map(|node| {
            if node.children().is_some()
                || node.entries().iter().any(|entry| {
                    entry.name().map(|name| name.value()) != Some("label")
                        || entry.value().as_string().is_none()
                })
            {
                return Err(kdl_parsing_error!(
                    "overlay entries accept only an optional string label".to_owned(),
                    node
                ));
            }
            let location = node.name().value().to_owned();
            let label = node
                .get("label")
                .and_then(|entry| entry.value().as_string())
                .unwrap_or(&location)
                .to_owned();
            if label.trim().is_empty() || location.trim().is_empty() {
                return Err(kdl_parsing_error!(
                    "overlay entries require a nonempty name and label".to_owned(),
                    node
                ));
            }
            Ok(PaneTabDescriptor {
                metadata: Default::default(),
                location,
                label,
                configuration: BTreeMap::new(),
                initial_cwd: None,
            })
        })
        .collect()
}

pub(super) fn to_kdl(tabs: &[PaneTabDescriptor]) -> KdlNode {
    let mut block = KdlNode::new("overlay_tab_plugins");
    let mut children = KdlDocument::new();
    for tab in tabs {
        let mut node = KdlNode::new(tab.location.clone());
        node.insert("label", tab.label.clone());
        children.nodes_mut().push(node);
    }
    block.set_children(children);
    block
}

impl Config {
    pub fn overlay_tab_plugin_declarations(&self) -> Vec<PaneTabDescriptor> {
        self.overlay_tab_plugins.clone().unwrap_or_default()
    }

    fn overlay_targets(&self, aliases: &PluginAliases) -> Result<Vec<PaneTabDescriptor>, String> {
        let mut tabs = self.overlay_tab_plugin_declarations();
        for tab in &mut tabs {
            yinz_runtime::plugin_location::validate_pane_tab(&tab.location, aliases).map_err(
                |error| {
                    format!(
                        "Invalid overlay_tab_plugins entry {:?}: {error}",
                        tab.location
                    )
                },
            )?;
            tab.populate_plugin_alias(aliases);
        }
        Ok(tabs)
    }

    /// Keep the incoming, validated targets only for the collision caused by
    /// attaching to this session. Neither set of declarations is rewritten.
    pub fn prepare_attachment_tabs(&mut self, shared: &PluginAliases) -> Result<(), String> {
        let Some(tabs) = &self.overlay_tab_plugins else {
            return Ok(());
        };
        if !tabs
            .iter()
            .any(|tab| shared.aliases.contains_key(&tab.location))
        {
            return Ok(());
        }
        let mut aliases = self.plugins.clone();
        aliases.merge(shared.clone());
        let conflict = self.overlay_targets(&aliases)?;
        if self.validate_overlay_targets(conflict.clone()).is_err() {
            // A saved client may already have displaced tabs whose aliases are
            // no longer shared. Compare the incoming effective locations before
            // URL normalization and keep live settings for unchanged locations.
            let mut targets = self.effective_overlay_targets()?;
            let mut displaced = Vec::new();
            for (index, (target, merged)) in targets.iter_mut().zip(&conflict).enumerate() {
                if target.location == merged.location {
                    target.clone_from(merged);
                } else {
                    displaced.push(index);
                }
            }
            let validated = self.validate_overlay_targets(targets)?;
            let shadowed = displaced
                .into_iter()
                .map(|index| (index, validated[index].clone()))
                .collect();
            self.overlay_tab_fallback = Some(Box::new(OverlayTabFallback {
                declarations: tabs.clone(),
                conflict_locations: conflict.into_iter().map(|tab| tab.location).collect(),
                shadowed,
            }));
        }
        Ok(())
    }

    fn attachment_fallback(&self, targets: &[PaneTabDescriptor]) -> Option<&OverlayTabFallback> {
        self.overlay_tab_fallback.as_deref().filter(|fallback| {
            self.overlay_tab_plugins.as_ref() == Some(&fallback.declarations)
                && targets
                    .iter()
                    .map(|tab| &tab.location)
                    .eq(&fallback.conflict_locations)
        })
    }

    /// Once the attachment has accepted different targets, returning to the
    /// former collision is a new invalid edit, not an attachment fallback.
    pub fn discard_obsolete_attachment_tabs(&mut self) {
        if self.overlay_tab_fallback.is_some()
            && self
                .overlay_targets(&self.plugins)
                .ok()
                .and_then(|tabs| self.attachment_fallback(&tabs))
                .is_none()
        {
            self.overlay_tab_fallback = None;
        }
    }

    fn effective_overlay_targets(&self) -> Result<Vec<PaneTabDescriptor>, String> {
        let mut targets = self.overlay_targets(&self.plugins)?;
        if let Some(fallback) = self.attachment_fallback(&targets) {
            // A resolved URL can itself be an alias name. Validate the targets
            // directly, without looking them up in the alias table again.
            for (&index, target) in &fallback.shadowed {
                targets[index].clone_from(target);
            }
        }
        Ok(targets)
    }

    pub fn resolved_overlay_tab_plugins(&self) -> Result<Vec<PaneTabDescriptor>, String> {
        self.validate_overlay_targets(self.effective_overlay_targets()?)
    }

    /// A standalone update snapshot has no attachment context. Encode only
    /// the shadowed slots, leaving live declarations and editor inputs alone.
    pub(super) fn attachment_snapshot(&self) -> Result<Option<Self>, ConfigError> {
        if self.overlay_tab_fallback.is_none() {
            return Ok(None);
        }
        let Some(fallback) = self.attachment_fallback(
            &self
                .overlay_targets(&self.plugins)
                .map_err(|error| ConfigError::Std(error.into()))?,
        ) else {
            return Ok(None);
        };
        let mut snapshot = self.clone();
        let mut tabs = fallback.declarations.clone();
        for (&index, target) in &fallback.shadowed {
            let tab = &mut tabs[index];
            if !snapshot.plugins.aliases.contains_key(&target.location)
                && target.configuration.is_empty()
                && target.initial_cwd.is_none()
            {
                tab.location.clone_from(&target.location);
                continue;
            }
            // A literal cannot carry alias settings or bypass a URL-shaped key.
            let mut name = format!("overlay-tab-{index}");
            while snapshot.plugins.aliases.contains_key(&name) {
                name.push('_');
            }
            let plugin = yinz_runtime::plugin_location::run_plugin_from_url(&target.location)?
                .with_configuration(target.configuration.clone())
                .with_initial_cwd(target.initial_cwd.clone());
            snapshot.plugins.aliases.insert(name.clone(), plugin);
            tab.location = name;
        }
        snapshot.overlay_tab_plugins = Some(tabs);
        snapshot.overlay_tab_fallback = None;
        Ok(Some(snapshot))
    }

    fn validate_overlay_targets(
        &self,
        mut tabs: Vec<PaneTabDescriptor>,
    ) -> Result<Vec<PaneTabDescriptor>, String> {
        #[derive(Eq, PartialEq, Ord, PartialOrd)]
        enum Target {
            Manifest(std::path::PathBuf),
            Location(yinz_types::input::layout::RunPluginLocation),
        }
        let mut seen = BTreeSet::new();
        for (tab, declaration) in tabs
            .iter_mut()
            .zip(self.overlay_tab_plugins.iter().flatten())
        {
            let name = &declaration.location;
            let run = yinz_runtime::plugin_location::run_plugin_from_url(&tab.location)
                .map_err(|error| format!("Invalid overlay_tab_plugins entry {name:?}: {error}"))?;
            let identity = crate::plugins::PluginConfig::overlay_identity(&run)
                .map_err(|error| format!("Cannot use the overlay tab {name}: {error:#}"))?
                .map_or_else(|| Target::Location(run.location.clone()), Target::Manifest);
            if !seen.insert(identity) {
                return Err(format!(
                    "Duplicate resolved plugin in overlay_tab_plugins: {name}"
                ));
            }
            tab.location = run.location_for_serialization();
        }
        Ok(tabs)
    }
}

#[cfg(test)]
#[path = "unit/overlay_tab_plugins.rs"]
mod tests;
