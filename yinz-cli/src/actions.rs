//! Translate CLI options into validated application actions.

mod agents;
pub(crate) mod keys;
mod layouts;
mod panes;

use crate::args::CliAction;
pub use agents::actions_from_hook_report;
use std::path::PathBuf;
use std::str::FromStr;
use uuid::Uuid;
use yinz_config::config::{Config, ConfigError};
use yinz_types::command::PaneTarget;
use yinz_types::data::{NewPanePlacement, PaneId, UnblockCondition};
use yinz_types::geometry::{Direction, FloatingPaneCoordinates};
use yinz_types::input::actions::{warp_placement, Action};
pub use yinz_types::input::command::{OpenFilePayload, RunCommandAction};
use yinz_types::input::layout::{PluginAlias, PluginUserConfiguration, RunPluginOrAlias};
use yinz_types::input::plugins::PluginsConfigError;
use yinz_types::internal_ids::TabId;

fn parse_pane_id(pane_id: &str) -> Result<PaneId, String> {
    PaneId::from_str(pane_id).map_err(|_| {
        format!(
            "Malformed pane id: {pane_id}, expecting either a bare integer (eg. 1), a terminal pane id (eg. terminal_1) or a plugin pane id (eg. plugin_1)"
        )
    })
}

fn optional_pane_id(pane_id: Option<String>) -> Result<Option<PaneId>, String> {
    pane_id.as_deref().map(parse_pane_id).transpose()
}

fn caller_pane_id(pane_id: Option<&str>) -> Result<PaneId, String> {
    parse_pane_id(pane_id.ok_or("No --pane-id provided and no resolved caller pane")?)
}

/// How session-side paths in CLI actions are resolved.
///
/// Input files (layouts, request JSON, config fragments) are still read locally.
pub enum PathResolution {
    /// Resolve paths against the caller's directory, read only when the action needs it.
    Local(Box<dyn Fn() -> PathBuf>),
    /// Leave paths for the target session to resolve, without a local cwd default.
    Session,
}

impl PathResolution {
    fn resolve(&self) -> ResolvedPaths {
        match self {
            Self::Local(get_current_dir) => ResolvedPaths::Local(get_current_dir()),
            Self::Session => ResolvedPaths::Session,
        }
    }
}

/// A snapshot of the path context for an action that needs directory resolution.
enum ResolvedPaths {
    Local(PathBuf),
    Session,
}

impl ResolvedPaths {
    fn join(&self, path: PathBuf) -> PathBuf {
        match self {
            Self::Local(current_dir) => current_dir.join(path),
            Self::Session => path,
        }
    }

    fn default_dir(&self) -> Option<PathBuf> {
        match self {
            Self::Local(current_dir) => Some(current_dir.clone()),
            Self::Session => None,
        }
    }

    fn cwd(&self, cwd: Option<PathBuf>) -> Option<PathBuf> {
        cwd.map(|path| self.join(path))
            .or_else(|| self.default_dir())
    }

    fn plugin_or_alias(
        &self,
        url: &str,
        configuration: Option<PluginUserConfiguration>,
    ) -> Result<RunPluginOrAlias, String> {
        let configuration = configuration.map(PluginUserConfiguration::into_inner);
        match self {
            Self::Session => {
                yinz_runtime::plugin_location::run_plugin_or_alias_from_url_unresolved(
                    url,
                    &configuration,
                )
            },
            Self::Local(current_dir) => {
                yinz_runtime::plugin_location::run_plugin_or_alias_from_url(
                    url,
                    &configuration,
                    None,
                    Some(current_dir.clone()),
                )
            },
        }
    }

    fn pane_plugin(
        &self,
        url: &str,
        configuration: Option<PluginUserConfiguration>,
        alias_cwd: Option<PathBuf>,
    ) -> Result<RunPluginOrAlias, String> {
        let cwd = alias_cwd.clone().or_else(|| self.default_dir());
        let parsed = match self {
            Self::Session => {
                yinz_runtime::plugin_location::run_plugin_from_url_unresolved(url, cwd.clone())
            },
            Self::Local(_) => {
                yinz_runtime::plugin_location::run_plugin_from_url_with_cwd(url, cwd.clone())
            },
        };
        match parsed {
            Ok(mut plugin) => {
                if let Some(configuration) = configuration {
                    plugin.configuration = configuration;
                }
                plugin.initial_cwd = cwd;
                Ok(RunPluginOrAlias::RunPlugin(plugin))
            },
            Err(
                error @ (PluginsConfigError::UnsupportedSchemePlugin(_)
                | PluginsConfigError::InvalidRepository(_)),
            ) => Err(error.to_string()),
            Err(_) => {
                let mut alias = PluginAlias::new(
                    url,
                    &configuration.map(PluginUserConfiguration::into_inner),
                    alias_cwd,
                );
                alias.set_caller_cwd_if_not_set(self.default_dir());
                Ok(RunPluginOrAlias::Alias(alias))
            },
        }
    }
}

fn unblock_on_exit(success: bool, failure: bool, any: bool) -> Option<UnblockCondition> {
    if success {
        Some(UnblockCondition::OnExitSuccess)
    } else if failure {
        Some(UnblockCondition::OnExitFailure)
    } else if any {
        Some(UnblockCondition::OnAnyExit)
    } else {
        None
    }
}

fn pane_command(
    command: Vec<String>,
    target: PaneTarget,
    cwd: Option<PathBuf>,
    direction: Option<Direction>,
    close_on_exit: bool,
    start_suspended: bool,
) -> Option<RunCommandAction> {
    let mut args = command.into_iter();
    let program = args.next();
    // A local default shell needs no action. A remote login shell still needs the host,
    // and closes on logout even if explicit commands would be held.
    let remote_default_shell = program.is_none();
    if remote_default_shell && !target.is_remote() {
        return None;
    }
    Some(RunCommandAction {
        command: program.unwrap_or_default().into(),
        args: args.collect(),
        cwd,
        direction,
        hold_on_close: !remote_default_shell && !close_on_exit,
        hold_on_start: !remote_default_shell && start_suspended,
        target,
        remote_default_shell,
        ..Default::default()
    })
}

/// Translate CLI actions using explicit local or session-side path resolution.
/// Input files (layouts, request JSON, config fragments) are still read locally.
///
/// A layout named without `--layout-dir` resolves against `config.options.layout_dir`. Callers
/// fill that in with the discovered layout dir (`ConfigSearch::default_layout_dir`) when the
/// configuration sets none; nothing here searches for a config dir. A `reconfigure` fragment's
/// actions resolve against the same dir.
pub fn actions_from_cli(
    cli_action: CliAction,
    path_resolution: PathResolution,
    config: Option<Config>,
) -> Result<Vec<Action>, String> {
    let action = match cli_action {
        CliAction::Write { bytes, pane_id } => match optional_pane_id(pane_id)? {
            Some(pane_id) => Action::WriteToPaneId {
                key_with_modifier: None,
                bytes,
                pane_id,
            },
            None => Action::Write {
                key_with_modifier: None,
                bytes,
                is_kitty_keyboard_protocol: false,
            },
        },
        CliAction::WriteChars { chars, pane_id } => match optional_pane_id(pane_id)? {
            Some(pane_id) => Action::WriteCharsToPaneId { chars, pane_id },
            None => Action::WriteChars { chars },
        },
        CliAction::Paste { chars, pane_id } => Action::Paste {
            chars,
            pane_id: optional_pane_id(pane_id)?,
        },
        CliAction::SendKeys { keys, pane_id } => return keys::send_keys(keys, pane_id),
        CliAction::Resize {
            resize,
            direction,
            pane_id,
        } => match optional_pane_id(pane_id)? {
            Some(pane_id) => Action::ResizeByPaneId {
                pane_id,
                resize,
                direction,
            },
            None => Action::Resize { resize, direction },
        },
        CliAction::FocusNextPane => Action::FocusNextPane,
        CliAction::FocusPreviousPane => Action::FocusPreviousPane,
        CliAction::FocusPaneId { pane_id } => {
            let pane_id = parse_pane_id(&pane_id)?;
            Action::FocusPaneByPaneId { pane_id }
        },
        CliAction::WarpPane {
            to_session,
            pane_id,
            focused_tab,
            floating,
        } => {
            let pane_id = optional_pane_id(pane_id)?;
            if to_session.trim().is_empty() {
                return Err("--to-session cannot be empty".to_owned());
            }
            Action::WarpPane {
                pane_id,
                to_session: to_session.into(),
                placement: warp_placement(focused_tab, floating),
            }
        },
        CliAction::WarpTab {
            to_session,
            from_session,
            tab_id,
        } => match (to_session, from_session) {
            (Some(to_session), None) => {
                if to_session.trim().is_empty() {
                    return Err("--to-session cannot be empty".to_owned());
                }
                Action::WarpTab {
                    tab_id,
                    to_session: to_session.into(),
                }
            },
            (None, Some(from_session)) => {
                if from_session.trim().is_empty() {
                    return Err("--from-session cannot be empty".to_owned());
                }
                // Unlike the push, there is no focused tab to fall back on:
                // the tab being named lives in a session that is not ours.
                let tab_id =
                    tab_id.ok_or_else(|| "--from-session also needs --tab-id".to_owned())?;
                Action::WarpTabFrom {
                    from_session: from_session.into(),
                    tab_id,
                }
            },
            _ => {
                return Err(
                    "warp-tab needs exactly one of --to-session or --from-session".to_owned(),
                )
            },
        },
        CliAction::FocusPaneTabs => Action::FocusPaneTabs,
        CliAction::PreviousPaneTab => Action::PreviousPaneTab,
        CliAction::NextPaneTab => Action::NextPaneTab,
        CliAction::FocusLastPane => Action::FocusLastPane,
        CliAction::MoveFocus { direction } => Action::MoveFocus { direction },
        CliAction::MoveFocusOrTab { direction } => Action::MoveFocusOrTab { direction },
        CliAction::MovePane { direction, pane_id } => match optional_pane_id(pane_id)? {
            Some(pane_id) => Action::MovePaneByPaneId { pane_id, direction },
            None => Action::MovePane { direction },
        },
        CliAction::MovePaneBackwards { pane_id } => match optional_pane_id(pane_id)? {
            Some(pane_id) => Action::MovePaneBackwardsByPaneId { pane_id },
            None => Action::MovePaneBackwards,
        },
        CliAction::MoveTab { direction, tab_id } => match tab_id {
            Some(id) => Action::MoveTabByTabId { id, direction },
            None => Action::MoveTab { direction },
        },
        CliAction::Clear { pane_id } => match optional_pane_id(pane_id)? {
            Some(pane_id) => Action::ClearScreenByPaneId { pane_id },
            None => Action::ClearScreen,
        },
        CliAction::DumpScreen {
            path,
            full,
            pane_id,
            ansi,
        } => Action::DumpScreen {
            file_path: path
                .map(|path| {
                    // The server writes the file, and its directory is not the caller's.
                    let path = path_resolution.resolve().join(path);
                    path.into_os_string()
                        .into_string()
                        .map_err(|path| format!("--path must be valid UTF-8: {path:?}"))
                })
                .transpose()?,
            include_scrollback: full,
            pane_id: optional_pane_id(pane_id)?,
            ansi,
        },
        CliAction::DumpLayout => Action::DumpLayout,
        CliAction::SaveSession => Action::SaveSession,
        CliAction::EditScrollback { pane_id, ansi } => match optional_pane_id(pane_id)? {
            Some(pane_id) => Action::EditScrollbackByPaneId { pane_id, ansi },
            None => Action::EditScrollback { ansi },
        },
        CliAction::ScrollUp { pane_id } => match optional_pane_id(pane_id)? {
            Some(pane_id) => Action::ScrollUpByPaneId { pane_id },
            None => Action::ScrollUp,
        },
        CliAction::ScrollDown { pane_id } => match optional_pane_id(pane_id)? {
            Some(pane_id) => Action::ScrollDownByPaneId { pane_id },
            None => Action::ScrollDown,
        },
        CliAction::ScrollToBottom { pane_id } => match optional_pane_id(pane_id)? {
            Some(pane_id) => Action::ScrollToBottomByPaneId { pane_id },
            None => Action::ScrollToBottom,
        },
        CliAction::ScrollToTop { pane_id } => match optional_pane_id(pane_id)? {
            Some(pane_id) => Action::ScrollToTopByPaneId { pane_id },
            None => Action::ScrollToTop,
        },
        CliAction::PageScrollUp { pane_id } => match optional_pane_id(pane_id)? {
            Some(pane_id) => Action::PageScrollUpByPaneId { pane_id },
            None => Action::PageScrollUp,
        },
        CliAction::PageScrollDown { pane_id } => match optional_pane_id(pane_id)? {
            Some(pane_id) => Action::PageScrollDownByPaneId { pane_id },
            None => Action::PageScrollDown,
        },
        CliAction::HalfPageScrollUp { pane_id } => match optional_pane_id(pane_id)? {
            Some(pane_id) => Action::HalfPageScrollUpByPaneId { pane_id },
            None => Action::HalfPageScrollUp,
        },
        CliAction::HalfPageScrollDown { pane_id } => match optional_pane_id(pane_id)? {
            Some(pane_id) => Action::HalfPageScrollDownByPaneId { pane_id },
            None => Action::HalfPageScrollDown,
        },
        CliAction::ToggleFullscreen { pane_id } => match optional_pane_id(pane_id)? {
            Some(pane_id) => Action::ToggleFocusFullscreenByPaneId { pane_id },
            None => Action::ToggleFocusFullscreen,
        },
        CliAction::ToggleNoUiFullscreen { pane_id } => match optional_pane_id(pane_id)? {
            Some(pane_id) => Action::ToggleFocusNoUiFullscreenByPaneId { pane_id },
            None => Action::ToggleFocusNoUiFullscreen,
        },
        CliAction::TogglePaneFrames => Action::TogglePaneFrames,
        CliAction::SetPaneFrameStyle { style } => Action::SetPaneFrameStyle(style),
        CliAction::ToggleActiveSyncTab { tab_id } => match tab_id {
            Some(id) => Action::ToggleActiveSyncTabByTabId { id },
            None => Action::ToggleActiveSyncTab,
        },
        CliAction::NewPane {
            direction,
            command,
            remote_host,
            plugin,
            cwd,
            floating,
            in_place,
            close_replaced_pane,
            pane_id,
            name,
            close_on_exit,
            start_suspended,
            configuration,
            configuration_json,
            skip_plugin_cache,
            x,
            y,
            width,
            height,
            pinned,
            stacked,
            blocking,
            block_until_exit_success,
            block_until_exit_failure,
            block_until_exit,
            unblock_condition,
            near_current_pane,
            no_focus,
            borderless,
            overlay,
            modal,
            tab_id,
        } => panes::new_pane(
            direction,
            command,
            remote_host,
            plugin,
            cwd,
            floating,
            in_place,
            close_replaced_pane,
            pane_id,
            name,
            close_on_exit,
            start_suspended,
            configuration,
            configuration_json,
            skip_plugin_cache,
            x,
            y,
            width,
            height,
            pinned,
            stacked,
            blocking,
            unblock_condition.or_else(|| {
                unblock_on_exit(
                    block_until_exit_success,
                    block_until_exit_failure,
                    block_until_exit,
                )
            }),
            near_current_pane,
            no_focus,
            borderless,
            overlay,
            modal,
            tab_id,
            &path_resolution,
        )?,
        CliAction::Edit {
            direction,
            file,
            line_number,
            floating,
            in_place,
            close_replaced_pane,
            cwd,
            x,
            y,
            width,
            height,
            pinned,
            near_current_pane,
            no_focus,
            borderless,
            overlay,
            modal,
            tab_id,
        } => {
            let mut file = file;
            let paths = path_resolution.resolve();
            let cwd = paths.cwd(cwd);
            if matches!(paths, ResolvedPaths::Local(_))
                && file.is_relative()
                && let Some(cwd) = cwd.as_ref()
            {
                file = cwd.join(file);
            }
            Action::EditFile {
                payload: OpenFilePayload::new(file, line_number, cwd),
                direction,
                floating,
                in_place,
                close_replaced_pane,
                start_suppressed: false,
                placement: NewPanePlacement::floating_or_overlay(
                    x, y, width, height, pinned, borderless, overlay, modal,
                ),
                near_current_pane,
                no_focus,
                tab_id,
            }
        },
        CliAction::SwitchMode { input_mode } => Action::SwitchToMode { input_mode },
        CliAction::TogglePaneEmbedOrFloating { pane_id } => match optional_pane_id(pane_id)? {
            Some(pane_id) => Action::TogglePaneEmbedOrFloatingByPaneId { pane_id },
            None => Action::TogglePaneEmbedOrFloating,
        },
        CliAction::ToggleFloatingPanes { tab_id } => match tab_id {
            Some(id) => Action::ToggleFloatingPanesByTabId { id },
            None => Action::ToggleFloatingPanes,
        },
        CliAction::ShowFloatingPanes { tab_id } => Action::ShowFloatingPanes { tab_id },
        CliAction::HideFloatingPanes { tab_id } => Action::HideFloatingPanes { tab_id },
        CliAction::AreFloatingPanesVisible { tab_id } => Action::AreFloatingPanesVisible { tab_id },
        CliAction::ClosePane {
            pane_ref: Some(reference),
            ..
        } => Action::ClosePaneByRef {
            pane_ref: reference.into(),
        },
        CliAction::ClosePane {
            pane_id,
            pane_ref: None,
        } => match optional_pane_id(pane_id)? {
            Some(pane_id) => Action::CloseFocusByPaneId { pane_id },
            None => Action::CloseFocus,
        },
        CliAction::RenamePane { name, pane_id } => {
            let pane_id = optional_pane_id(pane_id)?;
            Action::RenamePaneByPaneId {
                pane_id,
                name: name.into_bytes(),
            }
        },
        CliAction::UndoRenamePane { pane_id } => match optional_pane_id(pane_id)? {
            Some(pane_id) => Action::UndoRenamePaneByPaneId { pane_id },
            None => Action::UndoRenamePane,
        },
        CliAction::NewTabGroup { name } => Action::NewNamedTabGroup { name },
        CliAction::ListTabGroups { json } => Action::ListTabGroups { output_json: json },
        CliAction::CurrentTabGroupInfo { json } => {
            Action::CurrentTabGroupInfo { output_json: json }
        },
        CliAction::GoToTabGroupById { id } => Action::SwitchTabGroup { id },
        CliAction::GoToTabGroupName { name, create } => Action::GoToTabGroupName { name, create },
        CliAction::RenameTabGroup { name, group_id } => match group_id {
            Some(id) => Action::RenameTabGroup { id, name },
            None => Action::RenameCurrentTabGroup { name },
        },
        CliAction::CloseTabGroup { group_id } => match group_id {
            Some(id) => Action::CloseTabGroup { id },
            None => Action::CloseCurrentTabGroup,
        },
        CliAction::RenameTabGroupById { id, name } => Action::RenameTabGroup { id, name },
        CliAction::CloseTabGroupById { id } => Action::CloseTabGroup { id },
        CliAction::GoToNextTabGroup => Action::GoToNextTabGroup,
        CliAction::GoToPreviousTabGroup => Action::GoToPreviousTabGroup,
        CliAction::GoToTabInGroup { index } => Action::GoToTabInGroup { index },
        CliAction::MovePaneToNextTabGroup => Action::MovePaneToNextTabGroup,
        CliAction::MovePaneToPreviousTabGroup => Action::MovePaneToPreviousTabGroup,
        CliAction::GoToNextTab => Action::GoToNextTab,
        CliAction::GoToPreviousTab => Action::GoToPreviousTab,
        CliAction::CloseTab { tab_id } => match tab_id {
            Some(id) => Action::CloseTabById { id },
            None => Action::CloseTab,
        },
        CliAction::GoToTab { index } => Action::GoToTab { index },
        CliAction::GoToTabName { name, create } => Action::GoToTabName { name, create },
        CliAction::RenameTab { name, tab_id } => match tab_id {
            Some(id) => Action::RenameTabById { id, name },
            None => {
                return Ok(vec![
                    Action::TabNameInput { input: vec![0] },
                    Action::TabNameInput {
                        input: name.into_bytes(),
                    },
                ])
            },
        },
        CliAction::UndoRenameTab { tab_id } => match tab_id {
            Some(id) => Action::UndoRenameTabByTabId { id },
            None => Action::UndoRenameTab,
        },
        CliAction::GoToTabById { id } => Action::GoToTabById {
            id: TabId::try_from(id).map_err(|_| "Tab id is out of range")?,
        },
        CliAction::CloseTabById { id } => Action::CloseTabById {
            id: TabId::try_from(id).map_err(|_| "Tab id is out of range")?,
        },
        CliAction::RenameTabById { id, name } => Action::RenameTabById {
            id: TabId::try_from(id).map_err(|_| "Tab id is out of range")?,
            name,
        },
        CliAction::NewTab {
            name,
            layout,
            layout_string,
            layout_dir,
            cwd,
            initial_command,
            initial_plugin,
            close_on_exit,
            start_suspended,
            block_until_exit_success,
            block_until_exit_failure,
            block_until_exit,
            no_focus,
        } => {
            return layouts::new_tab(
                name,
                layout,
                layout_string,
                layout_dir,
                cwd,
                initial_command,
                initial_plugin,
                close_on_exit,
                start_suspended,
                unblock_on_exit(
                    block_until_exit_success,
                    block_until_exit_failure,
                    block_until_exit,
                ),
                no_focus,
                &path_resolution,
                config,
            )
        },
        CliAction::PreviousSwapLayout { tab_id } => match tab_id {
            Some(id) => Action::PreviousSwapLayoutByTabId { id },
            None => Action::PreviousSwapLayout,
        },
        CliAction::NextSwapLayout { tab_id } => match tab_id {
            Some(id) => Action::NextSwapLayoutByTabId { id },
            None => Action::NextSwapLayout,
        },
        CliAction::OverrideLayout {
            layout,
            layout_string,
            layout_dir,
            retain_existing_terminal_panes,
            retain_existing_plugin_panes,
            apply_only_to_active_tab,
        } => layouts::override_layout(
            layout,
            layout_string,
            layout_dir,
            retain_existing_terminal_panes,
            retain_existing_plugin_panes,
            apply_only_to_active_tab,
            config,
        )?,
        CliAction::QueryTabNames => Action::QueryTabNames,
        CliAction::StartOrReloadPlugin {
            url,
            configuration,
            configuration_json,
        } => {
            let configuration = select_configuration(configuration, configuration_json)?;
            let paths = path_resolution.resolve();
            Action::StartOrReloadPlugin {
                plugin: paths.plugin_or_alias(&url, configuration)?,
            }
        },
        CliAction::LaunchOrFocusPlugin {
            url,
            floating,
            in_place,
            close_replaced_pane,
            move_to_focused_tab,
            configuration,
            configuration_json,
            skip_plugin_cache,
            tab_id,
        } => {
            let configuration = select_configuration(configuration, configuration_json)?;
            let paths = path_resolution.resolve();
            Action::LaunchOrFocusPlugin {
                plugin: paths.plugin_or_alias(&url, configuration)?,
                should_float: floating,
                move_to_focused_tab,
                should_open_in_place: in_place,
                close_replaced_pane,
                skip_cache: skip_plugin_cache,
                tab_id,
            }
        },
        CliAction::LaunchPlugin {
            url,
            floating,
            in_place,
            close_replaced_pane,
            configuration,
            configuration_json,
            skip_plugin_cache,
            no_focus,
            tab_id,
        } => {
            let configuration = select_configuration(configuration, configuration_json)?;
            let paths = path_resolution.resolve();
            Action::LaunchPlugin {
                plugin: paths.plugin_or_alias(&url, configuration)?,
                should_float: floating,
                should_open_in_place: in_place,
                close_replaced_pane,
                skip_cache: skip_plugin_cache,
                cwd: paths.default_dir(),
                no_focus,
                tab_id,
            }
        },
        CliAction::RenameSession { name } => Action::RenameSession { name: name.into() },
        CliAction::Reconfigure { kdl, file, write } => {
            let fragment = match (kdl, file) {
                (Some(_), Some(_)) => {
                    return Err("give the config as --kdl or --file, not both".to_string())
                },
                (Some(kdl), None) => kdl,
                (None, Some(file)) => std::fs::read_to_string(&file)
                    .map_err(|e| format!("failed to read {}: {e}", file.display()))?,
                (None, None) => {
                    use std::io::Read;
                    let mut kdl = String::new();
                    std::io::stdin().read_to_string(&mut kdl).map_err(|e| {
                        format!("failed to read the config fragment from stdin: {e}")
                    })?;
                    kdl
                },
            };
            reconfigure_action(fragment, FragmentOrigin::User, write, config)?
        },
        CliAction::SetHook { point, url, write } => {
            let point = yinz_types::input::hooks::HookPoint::from_str(&point)?;
            let fragment = format!("hooks {{\n    {} {}\n}}\n", point, kdl_string(&url));
            reconfigure_action(fragment, FragmentOrigin::SetHook, write, config)?
        },
        CliAction::Wait(_) => return Err("waits require a subscribing CLI client".into()),
        CliAction::Operations(command) => command.action(&mut std::io::stdin())?,
        CliAction::Projects(command) => command.action()?,
        CliAction::Notify { text, .. } => Action::Notify(text),
        CliAction::Pipe {
            focus_plugin,
            name,
            payload,
            args,
            plugin,
            plugin_configuration,
            configuration_json,
            force_launch_plugin,
            skip_plugin_cache,
            floating_plugin,
            in_place_plugin,
            plugin_cwd,
            plugin_title,
        } => {
            let plugin_configuration =
                select_configuration(plugin_configuration, configuration_json)?;
            let paths = path_resolution.resolve();
            let cwd = paths.cwd(plugin_cwd);
            let pipe_id = Uuid::new_v4().to_string();
            Action::CliPipe {
                focus_plugin,
                pipe_id,
                name,
                payload,
                args: args.map(PluginUserConfiguration::into_inner),
                plugin,
                configuration: plugin_configuration.map(PluginUserConfiguration::into_inner),
                launch_new: force_launch_plugin,
                floating: floating_plugin,
                in_place: in_place_plugin,
                cwd,
                pane_title: plugin_title,
                skip_cache: skip_plugin_cache,
            }
        },
        CliAction::ListClients => Action::ListClients,
        CliAction::ListPanes {
            tab,
            command,
            state,
            geometry,
            all,
            json,
        } => Action::ListPanes {
            show_tab: tab,
            show_command: command,
            show_state: state,
            show_geometry: geometry,
            show_all: all,
            output_json: json,
            omit_commands: false,
        },
        CliAction::ListTabs {
            state,
            dimensions,
            panes,
            layout,
            all,
            json,
        } => Action::ListTabs {
            show_state: state,
            show_dimensions: dimensions,
            show_panes: panes,
            show_layout: layout,
            show_all: all,
            output_json: json,
        },
        CliAction::CurrentTabInfo { json } => Action::CurrentTabInfo { output_json: json },
        CliAction::TogglePanePinned { pane_id } => match optional_pane_id(pane_id)? {
            Some(pane_id) => Action::TogglePanePinnedByPaneId { pane_id },
            None => Action::TogglePanePinned,
        },
        CliAction::StackPanes { pane_ids } => {
            let mut malformed_ids = vec![];
            let pane_ids = pane_ids
                .iter()
                .filter_map(
                    |stringified_pane_id| match PaneId::from_str(stringified_pane_id) {
                        Ok(pane_id) => Some(pane_id),
                        Err(_e) => {
                            malformed_ids.push(stringified_pane_id.to_owned());
                            None
                        },
                    },
                )
                .collect();
            if !malformed_ids.is_empty() {
                return Err(format!(
                    "Malformed pane ids: {}, expecting a space separated list of either a bare integer (eg. 1), a terminal pane id (eg. terminal_1) or a plugin pane id (eg. plugin_1)",
                    malformed_ids.join(", ")
                ));
            }
            Action::StackPanes { pane_ids }
        },
        CliAction::ChangeFloatingPaneCoordinates {
            pane_id,
            x,
            y,
            width,
            height,
            pinned,
            borderless,
        } => {
            let Some(coordinates) =
                FloatingPaneCoordinates::new(x, y, width, height, pinned, borderless)
            else {
                return Err("Failed to parse floating pane coordinates".to_string());
            };
            let pane_id = parse_pane_id(&pane_id)?;
            Action::ChangeFloatingPaneCoordinates {
                pane_id,
                coordinates,
            }
        },
        CliAction::TogglePaneBorderless { pane_id } => Action::TogglePaneBorderless {
            pane_id: parse_pane_id(&pane_id)?,
        },
        CliAction::SetPaneBorderless {
            pane_id,
            borderless,
        } => Action::SetPaneBorderless {
            pane_id: parse_pane_id(&pane_id)?,
            borderless,
        },
        CliAction::AgentReport {
            pane_id,
            kind,
            state,
            detail,
            cwd,
            hook_json,
            clear,
            run_id,
        } => {
            return agents::agent_report(
                pane_id, kind, state, detail, cwd, hook_json, clear, run_id,
            )
        },
        CliAction::SetPaneColor {
            pane_id,
            fg,
            bg,
            reset,
        } => {
            let pane_id = caller_pane_id(pane_id.as_deref())?;
            let (fg, bg) = if reset { (None, None) } else { (fg, bg) };
            Action::SetPaneColor { pane_id, fg, bg }
        },
        CliAction::Detach => Action::Detach,
        CliAction::SetDarkTheme => Action::SetDarkTheme,
        CliAction::SetLightTheme => Action::SetLightTheme,
        CliAction::ToggleTheme => Action::ToggleTheme,
        CliAction::OpenSessions => Action::OpenSessions,
        CliAction::RunMacro { name, args } => Action::RunMacro {
            name,
            args: args.into_iter().collect(),
        },
        CliAction::SwitchSession {
            name,
            tab_position,
            pane_id,
            layout,
            layout_string,
            layout_dir,
            cwd,
        } => layouts::switch_session(
            name,
            tab_position,
            pane_id,
            layout,
            layout_string,
            layout_dir,
            cwd,
            &path_resolution,
            config,
        )?,
    };
    Ok(vec![action])
}

fn reconfigure_error_position(fragment: &str, error: &ConfigError) -> Option<(usize, usize)> {
    let ConfigError::KdlError(error) = error else {
        return None;
    };
    // External sources and synthetic empty spans don't identify a fragment entry.
    let len = error.len?;
    if error.src.is_some() || len == 0 {
        return None;
    }
    let offset = error.offset?;
    let end = offset.checked_add(len)?;
    fragment.get(offset..end)?;
    let mut prefix = fragment.get(..offset)?.chars().peekable();
    let (mut line, mut column) = (1, 1);
    // KDL treats CRLF as one newline and accepts several Unicode separators.
    while let Some(c) = prefix.next() {
        match c {
            '\r' | '\n' | '\u{85}' | '\u{c}' | '\u{2028}' | '\u{2029}' => {
                if c == '\r' {
                    prefix.next_if_eq(&'\n');
                }
                line += 1;
                column = 1;
            },
            _ => column += 1,
        }
    }
    Some((line, column))
}

enum FragmentOrigin {
    User,
    SetHook,
}

fn reconfigure_action(
    fragment: String,
    origin: FragmentOrigin,
    write_to_disk: bool,
    config: Option<Config>,
) -> Result<Action, String> {
    let base = config.unwrap_or_default();
    Config::from_kdl(&fragment, Some(base)).map_err(|e| {
        let position = match origin {
            FragmentOrigin::User => reconfigure_error_position(&fragment, &e),
            FragmentOrigin::SetHook => None,
        };
        // KdlError's Display is a fixed headline; its message names the entry.
        let detail = yinz_config::editor::validation_error(e);
        let message = format!("the config fragment does not parse: {detail}");
        match position {
            Some((line, column)) => format!("{message} (at {line}:{column})"),
            None => message,
        }
    })?;
    Ok(Action::Reconfigure {
        config: fragment,
        write_to_disk,
    })
}
fn kdl_string(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn select_configuration(
    legacy: Option<PluginUserConfiguration>,
    json: Option<PluginUserConfiguration>,
) -> Result<Option<PluginUserConfiguration>, String> {
    match (legacy, json) {
        (Some(_), Some(_)) => {
            Err("legacy configuration and --configuration-json are mutually exclusive".into())
        },
        (legacy, json) => Ok(legacy.or(json)),
    }
}

#[cfg(test)]
#[path = "unit/actions.rs"]
mod tests;

#[cfg(test)]
#[path = "unit/path_resolution.rs"]
mod path_resolution_tests;
