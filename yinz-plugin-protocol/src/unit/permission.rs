use super::*;
use strum::IntoEnumIterator;

#[test]
fn placement_does_not_change_the_permission_to_open_a_pane() {
    use CommandType::*;
    use PermissionType::{OpenFiles, OpenTerminalsOrPlugins, RunCommands};

    for (permission, placements) in [
        (
            RunCommands,
            &[
                OpenCommandPane,
                OpenCommandPaneFloating,
                OpenCommandPaneOverlay,
                OpenCommandPaneNearPlugin,
                OpenCommandPaneInGitCheckoutNearPlugin,
                OpenCommandPaneFloatingNearPlugin,
                OpenCommandPaneInPlace,
                OpenCommandPaneInPlaceOfPlugin,
                OpenCommandPaneBackground,
                OpenCommandPaneInPlaceOfPaneId,
                OpenCommandPaneInNewTab,
            ][..],
        ),
        (
            OpenFiles,
            &[
                OpenFile,
                OpenFileFloating,
                OpenFileNearPlugin,
                OpenFileFloatingNearPlugin,
                OpenFileInPlaceOfPlugin,
                OpenFileInPlace,
                OpenEditPaneInPlaceOfPaneId,
                OpenEditorPaneInNewTab,
            ],
        ),
        (
            OpenTerminalsOrPlugins,
            &[
                OpenTerminal,
                OpenTerminalNearPlugin,
                OpenTerminalFloating,
                OpenTerminalFloatingNearPlugin,
                OpenTerminalInPlace,
                OpenTerminalInPlaceOfPlugin,
                OpenTerminalPaneInPlaceOfPaneId,
                OpenPluginPaneInNewTab,
                OpenPluginPaneFloating,
                OpenPluginPaneInPlaceOfPaneId,
            ],
        ),
    ] {
        for &kind in placements {
            assert_eq!(command_permission(kind), Some(permission), "{kind}");
        }
    }
}

/// Every command that runs without a permission, pinned so a reviewer sees the list change —
/// in either direction: a command gated here must not be ungated in `command_permission`,
/// and every command not listed here must need something.
#[test]
fn the_commands_that_need_no_permission_are_exactly_these() {
    let ungated = [
        CommandType::ResolveNotification,
        CommandType::RequestPluginPermissions,
        CommandType::Subscribe,
        CommandType::Unsubscribe,
        CommandType::SetSelectable,
        CommandType::SetSelfMouseSelectionSupport,
        CommandType::ShowCursor,
        CommandType::HideSelf,
        CommandType::ShowSelf,
        CommandType::CloseSelf,
        CommandType::SetTimeout,
        CommandType::ReportPanic,
        CommandType::GetCellPixelSize,
        CommandType::GetClientTimezone,
        CommandType::GetPluginIds,
        CommandType::GetYinzVersion,
        CommandType::PostMessageTo,
        CommandType::PostMessageToPlugin,
        CommandType::SetCommands,
        CommandType::ReplyToCall,
        CommandType::ScanHostFolder,
        CommandType::WatchFilesystem,
        CommandType::GetLocalUtcOffset,
        CommandType::GetLocalTime,
    ];
    for kind in CommandType::iter() {
        assert_eq!(
            command_permission(kind).is_none(),
            ungated.contains(&kind),
            "{kind}"
        );
    }
}
