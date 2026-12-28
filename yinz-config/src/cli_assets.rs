use yinz_types::data::LayoutInfo;
use {
    crate::assets::get_default_themes, crate::config::Config, crate::theme::Themes,
    yinz_runtime::errors::prelude::*, yinz_runtime::ConfigSearch,
    yinz_types::input::layout::Layout,
};

use yinz_types::input::cli_assets::CliAssets;

/// Merges the built-in themes beneath `config`'s own `themes` block and the user's theme
/// directory above it. An unreadable theme directory or file is logged and skipped.
///
/// Serialized configuration omits file-sourced themes, so a configuration rebuilt from its own
/// KDL - as an in-place update's replacement server does - needs this to regain them.
pub fn attach_themes(config: &mut Config, assets: &CliAssets, search: &ConfigSearch) {
    crate::config::apply_themes(
        config,
        assets.configuration_options.clone(),
        assets.config_dir.clone(),
        search,
    )
    .map_err(|error| anyhow!("{}", error.diagnostic_message()))
    .context("load the user's theme directory")
    .non_fatal();
}

/// `config`'s file-sourced themes as a KDL `themes` document for an in-place update payload, or
/// empty when it has none. Serialized configuration omits them, and the theme directory may have
/// changed since the running server read it. Unmodified built-in themes are left out: the
/// replacement ships its own.
pub fn file_themes_to_string(config: &Config) -> String {
    let builtins = get_default_themes();
    let mut document = kdl::KdlDocument::new();
    if let Some(node) = config.themes.to_kdl_where(|name, theme| {
        theme.sourced_from_external_file && builtins.get_theme(name) != Some(theme)
    }) {
        document.nodes_mut().push(node);
    }
    document.to_string()
}

/// Gives a configuration decoded from an in-place update's KDL the themes serialization left out:
/// the built-ins beneath its own `themes` block and `carried`, from [`file_themes_to_string`],
/// above it. Sources that predate carrying themes send `None`; the theme directory is reread.
pub fn restore_themes(
    config: &mut Config,
    carried: Option<&str>,
    assets: &CliAssets,
    search: &ConfigSearch,
) -> anyhow::Result<()> {
    let Some(carried) = carried else {
        attach_themes(config, assets, search);
        return Ok(());
    };
    config.themes = get_default_themes().merge(std::mem::take(&mut config.themes));
    if !carried.trim().is_empty() {
        let sourced_from_external_file = true;
        let themes = Themes::from_string(carried, sourced_from_external_file)
            .map_err(|error| anyhow!("{}", error.diagnostic_message()))
            .context("decode carried file themes")?;
        config.themes = config.themes.merge(themes);
    }
    Ok(())
}

/// Read the selected publication and all its referenced layout files under one reader guard.
pub fn checked_checkpoint_path(
    directory: &std::path::Path,
    config: Config,
) -> anyhow::Result<Option<std::path::PathBuf>> {
    use yinz_runtime::session_checkpoint::SessionCheckpoint;
    let guard = SessionCheckpoint::read_named(directory)?;
    let Some(path) = guard.existing_layout_path()? else {
        return Ok(None);
    };
    read_named_layout(&guard, config)?;
    Ok(Some(path))
}

fn read_named_layout(
    guard: &yinz_runtime::session_checkpoint::SessionCheckpoint,
    config: Config,
) -> anyhow::Result<(Layout, Config)> {
    let path = guard.layout_path();
    let exact = path
        .to_str()
        .context("use a UTF-8 representable cache/checkpoint path")?;
    crate::layout::reopen_checked_native_layout(
        &LayoutInfo::File(exact.into(), Default::default()),
        config,
        // A checkpoint layout holds no key bindings.
        None,
    )
    .map_err(|error| {
        anyhow!(
            "Failed to parse resurrection layout {path:?}: {}",
            error.diagnostic_message()
        )
    })
}

pub fn load_named_startup(
    assets: &CliAssets,
    selection: &yinz_runtime::session_checkpoint::NamedStartup,
) -> anyhow::Result<(Config, Layout, bool)> {
    anyhow::ensure!(
        assets.config_file_path == selection.config.main
            && assets.config_dir.as_deref() == selection.config.layer_destination(),
        "named configuration differs from the selected input"
    );
    anyhow::ensure!(
        assets.force_run_layout_commands == selection.force
            && (!selection.force || selection.checkpoint.is_some()),
        "opening does not match the selected startup command policy"
    );
    let (config, first_run) = Config::load_named_config(&selection.config)
        .map_err(|error| anyhow!("{}", error.diagnostic_message()))?;
    let directory = selection.session_dir();
    let guard = yinz_runtime::session_checkpoint::SessionCheckpoint::read_named(&directory)?;
    let checkpoint = guard.existing_layout_path()?;
    anyhow::ensure!(
        checkpoint == selection.checkpoint,
        "checkpoint publication changed at {directory:?}"
    );
    let (layout, mut config) = if checkpoint.is_some() {
        let logical = directory.join(yinz_runtime::session_checkpoint::LAYOUT);
        anyhow::ensure!(
            !assets.checked_native_layout
                && matches!(&assets.layout,
            Some(LayoutInfo::File(path, _)) if std::path::Path::new(path) == logical),
            "expected checkpoint {logical:?}"
        );
        read_named_layout(&guard, config)?
    } else {
        anyhow::ensure!(
            assets.checked_native_layout,
            "expected fresh checked native opening"
        );
        let layout_dir = crate::config::selected_layout_dir(
            assets.configuration_options.as_ref(),
            &config,
            // The window looked in the config dir that it found, if there was one.
            selection.config.layers.clone(),
        );
        crate::layout::reopen_checked_native_layout(
            assets.layout.as_ref().context("missing native layout")?,
            config,
            layout_dir.as_deref(),
        )
        .map_err(|error| anyhow!("{}", error.diagnostic_message()))?
    };
    drop(guard);
    crate::config::apply_themes_with(
        &mut config,
        assets.configuration_options.clone(),
        selection
            .config
            .opening_dir()
            .map(std::path::Path::to_owned),
        crate::config::ConfigRead::Checked,
    )
    .map_err(|error| anyhow!("{}", error.diagnostic_message()))?;
    let config = config
        .resolve_repositories_in(
            selection.config.main.as_deref(),
            selection.config.layers.as_deref(),
        )
        .map_err(|error| anyhow!("{}", error.diagnostic_message()))?;
    Ok((config, layout, first_run))
}

/// The configuration and layout a client's assets select. Without an explicit config dir in the
/// assets, `search` finds the first existing conventional one.
pub fn load_config_and_layout(
    assets: &CliAssets,
    search: &ConfigSearch,
) -> anyhow::Result<(Config, Layout)> {
    let config_dir = crate::config::resolve_config_dir(assets.config_dir.as_deref(), search);
    let config = {
        if assets.should_ignore_config {
            Config::from_default_assets().unwrap_or_else(|_| Default::default())
        } else if let Some(ref path) = assets.config_file_path {
            let default_config =
                Config::from_default_assets().unwrap_or_else(|_| Default::default());
            let overlay_dir = yinz_runtime::home::get_config_overlay_dir(config_dir.clone());
            let layout_dir = yinz_runtime::home::get_layout_dir(config_dir.clone());
            Config::from_path_in(path, Some(default_config.clone()), layout_dir.as_deref())
                .unwrap_or(default_config)
                .with_overlay_dir(overlay_dir.as_deref())
        } else {
            Config::from_default_assets().unwrap_or_else(|_| Default::default())
        }
    };

    let selected_layout = {
        let layout_dir = assets
            .configuration_options
            .as_ref()
            .and_then(|e| e.layout_dir.clone())
            .or_else(|| config.options.layout_dir.clone())
            .or_else(|| config_dir.as_ref().map(|dir| dir.join("layouts")));
        // Resurrection uses the existing checkpoint handoff. A checked native
        // layout carries a selected file, even if it has the checkpoint's basename.
        let checkpoint = match assets.layout.as_ref() {
            Some(LayoutInfo::File(path, _))
                if !assets.checked_native_layout
                    && std::path::Path::new(path).is_absolute()
                    && std::path::Path::new(path).file_name()
                        == Some(std::ffi::OsStr::new(
                            yinz_runtime::session_checkpoint::LAYOUT,
                        )) =>
            {
                Some(yinz_runtime::session_checkpoint::SessionCheckpoint::read(
                    std::path::Path::new(path)
                        .parent()
                        .unwrap_or_else(|| std::path::Path::new(".")),
                )?)
            },
            _ => None,
        };
        if let Some(checkpoint) = checkpoint.as_ref() {
            Some(
                crate::layout::from_path_or_default(
                    Some(&checkpoint.layout_path()),
                    None,
                    config.clone(),
                )
                .map_err(|error| anyhow::anyhow!("failed to parse checkpoint layout: {error}"))?,
            )
        } else if assets.checked_native_layout {
            assets
                .layout
                .as_ref()
                .map(|identity| {
                    crate::layout::reopen_checked_native_layout(
                        identity,
                        config.clone(),
                        layout_dir.as_deref(),
                    )
                    .map_err(|error| anyhow::anyhow!("{}", error.diagnostic_message()))
                })
                .transpose()?
        } else {
            assets.layout.as_ref().and_then(|layout_info| {
                crate::layout::from_layout_info_with_config(
                    &layout_dir,
                    layout_info,
                    Some(config.clone()),
                )
                .ok()
            })
        }
    };
    let (mut layout, mut config_with_merged_layout_opts) = match selected_layout {
        Some(pair) => pair,
        None => (
            crate::layout::default_layout_asset()
                .map_err(|error| anyhow!("load the bundled default layout: {error}"))?,
            config,
        ),
    };

    if assets.force_run_layout_commands {
        layout.recursively_add_start_suspended(Some(false));
    }

    crate::config::apply_themes_with(
        &mut config_with_merged_layout_opts,
        assets.configuration_options.clone(),
        config_dir.clone(),
        crate::config::ConfigRead::Ordinary,
    )
    .map_err(|error| anyhow!("{}", error.diagnostic_message()))
    .context("load the user's theme directory")
    .non_fatal();

    let config = config_with_merged_layout_opts
        .resolve_repositories_in(assets.config_file_path.as_deref(), config_dir.as_deref())
        .map_err(|error| anyhow::anyhow!("failed to resolve plugin repositories: {error}"))?;
    Ok((config, layout))
}

#[cfg(test)]
#[path = "unit/cli_assets_tests.rs"]
mod tests;
