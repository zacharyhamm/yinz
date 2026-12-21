use super::*;
use yinz_layout_types::layout::{
    FloatingPaneLayout, Run, SwapFloatingLayout, SwapTiledLayout, TabLayoutInfo, TiledPaneLayout,
};
use yinz_layout_types::pane_tabs::PaneTabsLayout;

pub fn validate_binding(
    request: &RunPluginOrAlias,
    aliases: &PluginAliases,
) -> Result<(), PluginsConfigError> {
    validate_request(request)?;
    let mut candidate = request.clone();
    candidate.populate_run_plugin_if_needed(aliases);
    validate_request(&candidate)?;
    #[cfg(not(target_arch = "wasm32"))]
    refresh_file_identity(&mut candidate);
    validate_request(&candidate)
}

fn slot(
    run: Option<&Run>,
    tabs: Option<&PaneTabsLayout>,
    aliases: &PluginAliases,
) -> Result<(), PluginsConfigError> {
    if let Some(Run::Plugin(request)) = run {
        validate_binding(request, aliases)?;
    }
    if let Some(tabs) = tabs {
        for tab in &tabs.tabs {
            validate_path(Path::new(&tab.location))?;
            if let Some(run) = aliases.aliases.get(&tab.location) {
                validate_run(run)?;
            } else if let Err(error @ PluginsConfigError::UnsupportedSchemePlugin(_)) =
                run_plugin_from_url(&tab.location)
            {
                return Err(error);
            }
        }
    }
    Ok(())
}

pub fn validate_layout_plugins(
    tiled: Option<&TiledPaneLayout>,
    floating: &[FloatingPaneLayout],
    aliases: &PluginAliases,
) -> Result<(), PluginsConfigError> {
    if let Some(node) = tiled {
        slot(node.run.as_ref(), node.pane_tabs.as_ref(), aliases)?;
        for ignored in &node.run_instructions_to_ignore {
            slot(ignored.as_ref(), None, aliases)?;
        }
        for child in &node.children {
            validate_layout_plugins(Some(child), &[], aliases)?;
        }
    }
    for pane in floating {
        slot(pane.run.as_ref(), pane.pane_tabs.as_ref(), aliases)?;
    }
    Ok(())
}

pub fn validate_swaps(
    tiled: &[SwapTiledLayout],
    floating: &[SwapFloatingLayout],
    aliases: &PluginAliases,
) -> Result<(), PluginsConfigError> {
    for (layouts, _) in tiled {
        for layout in layouts.values() {
            validate_layout_plugins(Some(layout), &[], aliases)?;
        }
    }
    for (layouts, _) in floating {
        for layout in layouts.values() {
            validate_layout_plugins(None, layout, aliases)?;
        }
    }
    Ok(())
}

pub fn validate_override(
    tab: &TabLayoutInfo,
    aliases: &PluginAliases,
) -> Result<(), PluginsConfigError> {
    validate_layout_plugins(Some(&tab.tiled_layout), &tab.floating_layouts, aliases)?;
    validate_swaps(
        tab.swap_tiled_layouts.as_deref().unwrap_or_default(),
        tab.swap_floating_layouts.as_deref().unwrap_or_default(),
        aliases,
    )
}
