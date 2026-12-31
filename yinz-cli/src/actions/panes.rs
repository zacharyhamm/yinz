//! Terminal and plugin pane construction from CLI options.
use super::{optional_pane_id, pane_command, select_configuration};
use std::path::PathBuf;
use yinz_types::data::{NewPanePlacement, UnblockCondition};
use yinz_types::geometry::Direction;
use yinz_types::input::actions::Action;
use yinz_types::input::layout::PluginUserConfiguration;
use yinz_types::internal_ids::TabId;

pub(super) fn new_pane(
    direction: Option<Direction>,
    command: Vec<String>,
    remote_host: Option<String>,
    plugin: Option<String>,
    cwd: Option<PathBuf>,
    floating: bool,
    in_place: bool,
    close_replaced_pane: bool,
    pane_id: Option<String>,
    name: Option<String>,
    close_on_exit: bool,
    start_suspended: bool,
    configuration: Option<PluginUserConfiguration>,
    configuration_json: Option<PluginUserConfiguration>,
    skip_plugin_cache: bool,
    x: Option<String>,
    y: Option<String>,
    width: Option<String>,
    height: Option<String>,
    pinned: Option<bool>,
    stacked: bool,
    blocking: bool,
    unblock_condition: Option<UnblockCondition>,
    near_current_pane: bool,
    no_focus: bool,
    borderless: Option<bool>,
    overlay: Option<bool>,
    modal: Option<bool>,
    tab_id: Option<TabId>,
    path_resolution: &super::PathResolution,
) -> Result<Action, String> {
    let configuration = select_configuration(configuration, configuration_json)?;
    let target = remote_host
        .as_deref()
        .map(yinz_types::command::PaneTarget::ssh)
        .transpose()?
        .unwrap_or_default();
    let pane_id_to_replace = optional_pane_id(pane_id)?;
    let paths = path_resolution.resolve();
    let blocking = blocking || unblock_condition.is_some();
    if blocking && plugin.is_some() {
        return Err("Blocking panes do not support plugin variants".to_string());
    }

    let floating_placement = || {
        NewPanePlacement::floating_or_overlay(
            x, y, width, height, pinned, borderless, overlay, modal,
        )
    };
    if let Some(plugin) = plugin {
        // Only an explicit cwd may override the one configured for the alias.
        let alias_cwd = cwd.map(|path| paths.join(path));
        let cwd = alias_cwd.clone().or_else(|| paths.default_dir());
        let plugin = paths.pane_plugin(&plugin, configuration, alias_cwd)?;
        return Ok(if floating {
            Action::NewFloatingPluginPane {
                plugin,
                pane_name: name,
                skip_cache: skip_plugin_cache,
                cwd,
                placement: floating_placement(),
                no_focus,
                tab_id,
            }
        } else if in_place {
            Action::NewInPlacePluginPane {
                pane_id_to_replace,
                plugin,
                pane_name: name,
                skip_cache: skip_plugin_cache,
                close_replaced_pane,
                no_focus,
                tab_id,
            }
        } else {
            // Plugin loading can outlive the caller's focus, so tiled plugins have no direction.
            Action::NewTiledPluginPane {
                plugin,
                pane_name: name,
                skip_cache: skip_plugin_cache,
                cwd,
                no_focus,
                tab_id,
            }
        });
    }

    let command = if command.is_empty() && target.is_local() {
        // Omitted cwd still inherits from the pane. The server picks the configured
        // shell, including its arguments, even when the CLI runs on another host.
        cwd.map(|dir| super::RunCommandAction {
            use_default_shell: true,
            cwd: Some(paths.join(dir)),
            direction,
            ..Default::default()
        })
    } else {
        // A relative or omitted remote cwd belongs to the remote shell.
        let cwd = if target.is_remote() {
            cwd
        } else {
            paths.cwd(cwd)
        };
        pane_command(
            command,
            target,
            cwd,
            direction,
            close_on_exit,
            start_suspended,
        )
    };
    Ok(if blocking {
        let placement = if floating {
            floating_placement()
        } else if in_place {
            NewPanePlacement::InPlace {
                pane_id_to_replace,
                close_replaced_pane,
                borderless,
            }
        } else if stacked {
            NewPanePlacement::Stacked {
                pane_id_to_stack_under: None,
                borderless,
            }
        } else {
            NewPanePlacement::Tiled {
                direction,
                borderless,
            }
        };

        Action::NewBlockingPane {
            placement,
            pane_name: name,
            command,
            unblock_condition,
            near_current_pane,
            no_focus,
            tab_id,
        }
    } else if floating {
        Action::NewFloatingPane {
            command,
            pane_name: name,
            placement: floating_placement(),
            near_current_pane,
            no_focus,
            tab_id,
        }
    } else if in_place {
        Action::NewInPlacePane {
            command,
            pane_name: name,
            near_current_pane,
            no_focus,
            pane_id_to_replace,
            close_replaced_pane,
            tab_id,
        }
    } else if stacked {
        Action::NewStackedPane {
            command,
            pane_name: name,
            near_current_pane,
            no_focus,
            tab_id,
        }
    } else {
        Action::NewTiledPane {
            direction,
            command,
            pane_name: name,
            near_current_pane,
            no_focus,
            borderless,
            tab_id,
        }
    })
}
