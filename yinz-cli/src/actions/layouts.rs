//! Layout loading and validation for tab creation and session switching.
use super::{optional_pane_id, pane_command};
use miette::{NamedSource, Report};
use std::path::PathBuf;
use yinz_config::config::{Config, ConfigError};
use yinz_types::data::{CommandOrPlugin, LayoutInfo, UnblockCondition};
use yinz_types::input::actions::Action;
use yinz_types::internal_ids::TabNumber;

pub(super) fn new_tab(
    name: Option<String>,
    layout: Option<PathBuf>,
    layout_string: Option<String>,
    layout_dir: Option<PathBuf>,
    cwd: Option<PathBuf>,
    initial_command: Vec<String>,
    initial_plugin: Option<String>,
    close_on_exit: bool,
    start_suspended: bool,
    first_pane_unblock_condition: Option<UnblockCondition>,
    no_focus: bool,
    path_resolution: &super::PathResolution,
    config: Option<Config>,
) -> Result<Vec<Action>, String> {
    let paths = path_resolution.resolve();
    let explicit_cwd = cwd.map(|path| paths.join(path));
    let cwd = explicit_cwd.clone().or_else(|| paths.default_dir());
    // The tab owns the root directory. A layout (including the server's
    // new-tab template) can give the chosen slot its own subdirectory.
    let initial_pane = if let Some(url) = initial_plugin {
        // Resolve file URLs now. The host fills the launch cwd from the slot.
        let plugin = paths.pane_plugin(&url, None, cwd.clone())?;
        Some(CommandOrPlugin::Plugin(plugin.with_initial_cwd(None)))
    } else {
        pane_command(
            initial_command,
            Default::default(),
            None,
            None,
            close_on_exit,
            start_suspended,
        )
        .map(CommandOrPlugin::Command)
    };
    let initial_panes = initial_pane.map(|pane| vec![pane]);
    let mut layout = if let Some(raw_layout) = layout_string {
        yinz_config::layout::from_str(
            &raw_layout,
            "layout-string".to_owned(),
            None,
            explicit_cwd.clone(),
        )
        .map_err(|e| layout_error_report(e, None))?
    } else if let Some(layout_path) = layout {
        let layout_dir = layout_dir
            // The caller fills in the discovered layout dir; see `actions_from_cli`.
            .or_else(|| config.and_then(|c| c.options.layout_dir));

        let layout_source_name = layout_path
            .as_path()
            .as_os_str()
            .to_string_lossy()
            .to_string();
        let (path_to_raw_layout, raw_layout, swap_layouts) =
            yinz_config::layout::stringified_from_path_or_default(Some(&layout_path), layout_dir)
                .map_err(|e| format!("Failed to load layout: {}", e))?;
        let parsed_as = path_to_raw_layout.clone();
        yinz_config::layout::from_str(
            &raw_layout,
            path_to_raw_layout,
            swap_layouts.as_ref().map(|(f, p)| (f.as_str(), p.as_str())),
            explicit_cwd.clone(),
        )
        .map_err(|e| layout_error_report(e, Some((&parsed_as, layout_source_name))))?
    } else {
        let should_change_focus_to_new_tab = !no_focus;
        return Ok(vec![Action::NewTab {
            layout_source: None,
            unresolved_layout_dir: None,
            tiled_layout: None,
            floating_layouts: vec![],
            swap_tiled_layouts: None,
            swap_floating_layouts: None,
            tab_name: name,
            should_change_focus_to_new_tab,
            cwd,
            initial_panes,
            first_pane_unblock_condition,
        }]);
    };
    // Only --cwd overrides the layout's own root. Resolve relative paths against
    // the caller once, after parsing, without leaking a local directory to SSH.
    if explicit_cwd.is_none()
        && let Some(caller) = &cwd
    {
        layout.add_local_cwd(caller);
    }
    let explicit_tabs = layout.has_tabs();
    let focused_tab = layout.focused_tab_index;
    let tabs = layout.into_tab_layouts();
    // Respect explicit focus flags. Otherwise, focus the first eligible tab.
    // A template opens as a single tab regardless of its pane's focus setting.
    let mut needs_focus = !tabs.iter().any(|tab| tab.tiled_layout.focus == Some(true));
    let mut actions = Vec::with_capacity(tabs.len());
    let initial_panes = std::iter::repeat_n(initial_panes, tabs.len());
    for (tab, initial_panes) in tabs.into_iter().zip(initial_panes) {
        let mut tiled = tab.tiled_layout;
        // Validate all explicit tabs before the client dispatches the first one.
        if let Some(initial) = &initial_panes {
            yinz_types::input::actions::validate_initial_panes(&tiled, initial)?;
        }
        tiled.user_named |= tab.tab_name.is_none() && name.is_some();
        let focused = match focused_tab {
            Some(position) => tab.tab_index == position,
            None => {
                !explicit_tabs
                    || tiled
                        .focus
                        .unwrap_or_else(|| std::mem::take(&mut needs_focus))
            },
        };
        actions.push(Action::NewTab {
            layout_source: None,
            unresolved_layout_dir: None,
            tiled_layout: Some(tiled),
            floating_layouts: tab.floating_layouts,
            swap_tiled_layouts: tab.swap_tiled_layouts,
            swap_floating_layouts: tab.swap_floating_layouts,
            tab_name: tab.tab_name.or_else(|| name.clone()),
            should_change_focus_to_new_tab: !no_focus && focused,
            cwd: None,
            initial_panes,
            first_pane_unblock_condition,
        });
    }
    Ok(actions)
}

/// A layout that failed to parse, as the CLI prints it.
///
/// `from_kdl` has already turned KDL deserialization errors into `KdlError`s that carry the
/// failing file's source and the hints for the usual mistakes. `rename` maps the name the base
/// layout was parsed as to what the user typed; a swap layout's error keeps its own file.
fn layout_error_report(error: ConfigError, rename: Option<(&str, String)>) -> String {
    match error {
        ConfigError::KdlError(mut kdl_error) => {
            if let Some((parsed_as, typed)) = rename
                && let Some(src) = kdl_error.src.take()
            {
                kdl_error.src = Some(if src.name() == parsed_as {
                    NamedSource::new(typed, src.inner().clone())
                } else {
                    src
                });
            }
            let report: Report = kdl_error.into();
            format!("{:?}", report)
        },
        error => format!("{}", error),
    }
}

pub(super) fn override_layout(
    layout: Option<PathBuf>,
    layout_string: Option<String>,
    layout_dir: Option<PathBuf>,
    retain_existing_terminal_panes: bool,
    retain_existing_plugin_panes: bool,
    apply_only_to_active_tab: bool,
    config: Option<Config>,
) -> Result<Action, String> {
    // Determine layout_dir: CLI arg > config > default
    let layout_dir = layout_dir
        // The caller fills in the discovered layout dir; see `actions_from_cli`.
        .or_else(|| config.and_then(|c| c.options.layout_dir));

    // Load layout from string or file path
    let layout_source_name;
    let (path_to_raw_layout, raw_layout, swap_layouts) = if let Some(raw) = layout_string {
        layout_source_name = "layout-string".to_owned();
        (layout_source_name.clone(), raw, None)
    } else if let Some(layout_path) = &layout {
        layout_source_name = layout_path
            .as_path()
            .as_os_str()
            .to_string_lossy()
            .to_string();
        yinz_config::layout::stringified_from_path_or_default(Some(layout_path), layout_dir)
            .map_err(|e| format!("Failed to load layout: {}", e))?
    } else {
        return Err("Either layout or layout-string must be provided".to_string());
    };

    // Parse KDL layout
    let parsed_as = path_to_raw_layout.clone();
    let layout = yinz_config::layout::from_str(
        &raw_layout,
        path_to_raw_layout,
        swap_layouts.as_ref().map(|(f, p)| (f.as_str(), p.as_str())),
        None, // cwd
    )
    .map_err(|e| layout_error_report(e, Some((&parsed_as, layout_source_name))))?;

    Ok(Action::OverrideLayout {
        tabs: layout.into_tab_layouts(),
        retain_existing_terminal_panes,
        retain_existing_plugin_panes,
        apply_only_to_active_tab,
        unresolved_layout: None,
        layout_source: None,
    })
}

pub(super) fn switch_session(
    name: String,
    tab_position: Option<TabNumber>,
    pane_id: Option<String>,
    layout: Option<PathBuf>,
    layout_string: Option<String>,
    layout_dir: Option<PathBuf>,
    cwd: Option<PathBuf>,
    path_resolution: &super::PathResolution,
    config: Option<Config>,
) -> Result<Action, String> {
    let pane_id = optional_pane_id(pane_id)?;

    let paths = std::cell::LazyCell::new(|| path_resolution.resolve());
    let cwd = cwd.map(|cwd| paths.join(cwd));
    let layout_dir = layout_dir.map(|dir| paths.join(dir));

    let layout_info = if let Some(layout_string) = layout_string {
        // validate the layout string before sending it to the target session
        yinz_config::layout::from_str(&layout_string, "layout-string".to_owned(), None, None)
            .map_err(|e| layout_error_report(e, None))?;
        Some(LayoutInfo::Stringified(layout_string))
    } else if let Some(layout_path) = layout {
        let layout_dir = layout_dir
            // The caller fills in the discovered layout dir; see `actions_from_cli`.
            .or_else(|| config.and_then(|c| c.options.layout_dir));
        // validate the layout file before sending it to the target session
        yinz_config::layout::from_path_or_default_without_config(
            Some(&layout_path),
            layout_dir.clone(),
        )
        .map_err(|e| layout_error_report(e, None))?;
        if matches!(path_resolution, super::PathResolution::Session) {
            // The file is on this machine and the session is not, so its text has to travel.
            // A stringified layout has no sibling swap layout file.
            let (_, raw_layout, _) = yinz_config::layout::stringified_from_path_or_default(
                Some(&layout_path),
                layout_dir,
            )
            .map_err(|e| format!("Failed to load layout: {}", e))?;
            Some(LayoutInfo::Stringified(raw_layout))
        } else {
            yinz_config::layout::layout_info_from_config(&layout_dir, &Some(layout_path))
        }
    } else {
        None
    };

    Ok(Action::SwitchSession {
        name: name.into(),
        tab_position,
        pane_id,
        layout: layout_info,
        cwd,
    })
}
