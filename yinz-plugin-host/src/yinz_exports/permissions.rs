//! Plugin permission policy and permission-request lifecycle.

use crate::plugin_map::PluginEnv;
use crate::PluginInstruction;
use std::collections::HashSet;
use std::sync::atomic;
use yinz_config::permission::PermissionCache;
use yinz_plugin_protocol::command_permission;
use yinz_runtime::errors::prelude::*;
use yinz_types::data::{CommandType, EventType, PermissionStatus, PermissionType, PluginCommand};

/// What a layout file may do once loaded. A file is trusted without inspecting it - it can change
/// after any check, and its templates and swap layouts apply later - so applying or writing one
/// needs every permission a layout's panes can use.
pub(super) const LAYOUT_FILE_PERMISSIONS: [PermissionType; 3] = [
    PermissionType::OpenFiles,
    PermissionType::RunCommands,
    PermissionType::OpenTerminalsOrPlugins,
];

/// Grant another plugin permissions ahead of its prompt. Refused for anything but a builtin:
/// `check_command_permission` already waves a builtin through, so the gate has to be here, and
/// a non-builtin reaching it would be a plugin handing out authority it was never given.
pub(super) fn grant_plugin_permissions(
    env: &PluginEnv,
    plugin_url: String,
    permissions: Vec<PermissionType>,
) -> Result<()> {
    if !env.plugin_config.is_builtin() {
        return Err(anyhow!(
            "only a builtin plugin may grant permissions to another plugin; {} is not one",
            env.name()
        ));
    }
    env.senders
        .send_to_plugin(PluginInstruction::GrantPermissionsToLocation {
            plugin_url,
            permissions,
        })
        .with_context(|| format!("failed to grant permissions from {}", env.name()))
}

pub(super) fn request_permission(env: &PluginEnv, permissions: Vec<PermissionType>) -> Result<()> {
    // Fixed requests finish privately at the coordinator, before this cache path.
    anyhow::ensure!(!env.fixed_grants, "manifest grants are fixed at load");
    // Before either branch: from here on this plugin is waiting for an answer, and a denial it
    // meets in the meantime is a timing problem rather than a missing request. See
    // [`permission_answer_pending`].
    env.permissions_requested
        .store(true, atomic::Ordering::SeqCst);
    // Cached grants take effect synchronously; every answer still carries its runtime identity.
    use yinz_types::input::layout::RunPluginLocation;
    let key = env.plugin_config.local_manifest_key().unwrap_or_else(|| {
        match (&env.plugin_config.location, &env.resolved_source_path) {
            (RunPluginLocation::File(_), Some(path)) => RunPluginLocation::File(
                yinz_runtime::common_path::source_path(path, &env.plugin_cwd),
            ),
            (location, _) => location.clone(),
        }
        .to_string()
    });
    if PermissionCache::from_path(env.paths.permissions_cache().to_path_buf())
        .check_permissions(key, &permissions)
    {
        env.permissions
            .lock()
            .unwrap()
            .get_or_insert_with(HashSet::new)
            .extend(permissions.iter().copied());
    }
    env.senders
        .send_to_plugin(PluginInstruction::RequestPermissions {
            plugin_id: env.plugin_id,
            instance_id: env.instance_id,
            client_id: env.client_id,
            permissions,
        })
}

pub(super) fn ensure_plugin_permissions(
    env: &PluginEnv,
    permissions: impl IntoIterator<Item = PermissionType>,
) -> Result<()> {
    let missing: Vec<_> = permissions
        .into_iter()
        .filter(|permission| !has_permission(env, *permission))
        .collect();
    if missing.is_empty() {
        Ok(())
    } else {
        Err(anyhow!(
            "layout needs permissions this plugin has not been granted: {}",
            missing
                .into_iter()
                .map(|permission| permission.to_string())
                .collect::<Vec<_>>()
                .join(", ")
        ))
    }
}

/// Whether the plugin holds `permission`. Built-in plugins hold everything, as they do in
/// [`check_command_permission`].
pub(super) fn has_permission(env: &PluginEnv, permission: PermissionType) -> bool {
    if env.plugin_config.is_builtin() {
        return true;
    }
    env.permissions
        .lock()
        .unwrap()
        .as_ref()
        .map(|granted| granted.contains(&permission))
        .unwrap_or(false)
}

/// Whether this plugin has asked for permissions and is still waiting to hear back.
///
/// The window is real and every plugin passes through it: the grant, cached or freshly prompted
/// for, arrives as a `PermissionRequestResult` event, and `load` runs before any event does, so
/// a plugin that asks in `load` is refused everything for the rest of it however long ago the
/// permission was granted. A denial made in that window has a different fix from one made after
/// (wait for the answer, rather than ask), and a different fix again from the one a plugin that
/// never asked at all needs, which is why the request is tracked separately from its answer.
pub(crate) fn permission_answer_pending(plugin_env: &PluginEnv) -> bool {
    !plugin_env.plugin_config.is_builtin()
        && plugin_env
            .permissions_requested
            .load(atomic::Ordering::SeqCst)
        && plugin_env.permissions.lock().unwrap().is_none()
}

/// Whether `plugin_env` may run `command`, and which permission it is short of if not.
///
/// The runtime checks before dispatching so denied operations raise guest errors.
pub(crate) fn check_command_permission(
    plugin_env: &PluginEnv,
    command: &PluginCommand,
) -> (PermissionStatus, Option<PermissionType>) {
    if let PluginCommand::Subscribe(events) = command {
        for (event, permission) in [
            (
                EventType::ContextMenuEntryActivated,
                PermissionType::PublishContextMenuEntries,
            ),
            (
                EventType::StatusSegments,
                PermissionType::ViewStatusSegments,
            ),
            (
                EventType::StatusSegmentActivated,
                PermissionType::PublishStatusSegments,
            ),
        ] {
            if events.contains(&event) && !has_permission(plugin_env, permission) {
                return (PermissionStatus::Denied, Some(permission));
            }
        }
    }
    // Activation additionally needs the view grant that issued this handle.
    if matches!(command, PluginCommand::ActivateStatusSegment(_))
        && !has_permission(plugin_env, PermissionType::ViewStatusSegments)
    {
        return (
            PermissionStatus::Denied,
            Some(PermissionType::ViewStatusSegments),
        );
    }
    if matches!(command, PluginCommand::Pick(command) if !matches!(command, yinz_types::pick::PickCommand::Start { .. }))
    {
        return (PermissionStatus::Granted, None);
    }
    if matches!(command, PluginCommand::GetPluginInfo(id) if id.is_none_or(|id| id == plugin_env.plugin_id))
    {
        return (PermissionStatus::Granted, None);
    }
    if plugin_env.plugin_config.is_builtin() {
        // built-in plugins can do all the things because they're part of the application and
        // there's no use to deny them anything
        return (PermissionStatus::Granted, None);
    }
    if matches!(
        command,
        PluginCommand::PaneTabs(yinz_types::pane_tabs::PaneTabsCommand::Mount { .. })
    ) && !plugin_env
        .permissions
        .lock()
        .unwrap()
        .as_ref()
        .is_some_and(|permissions| permissions.contains(&PermissionType::OpenTerminalsOrPlugins))
    {
        return (
            PermissionStatus::Denied,
            Some(PermissionType::OpenTerminalsOrPlugins),
        );
    }
    // A saved or renamed layout file runs as a `LayoutInfo::File` when it is next loaded - as
    // `default.kdl`, by the next plain `yinz` start, with no plugin involved - so writing one
    // needs what applying one does, on top of `ChangeApplicationState` below.
    if matches!(
        command,
        PluginCommand::SaveLayout { .. } | PluginCommand::RenameLayout { .. }
    ) && let Some(permission) = LAYOUT_FILE_PERMISSIONS
        .into_iter()
        .find(|permission| !has_permission(plugin_env, *permission))
    {
        return (PermissionStatus::Denied, Some(permission));
    }
    // A layer takes keys the user types, and its actions run as the user. The first is checked
    // through `command_permission` below.
    if matches!(command, PluginCommand::SetInputLayer { .. })
        && has_permission(plugin_env, PermissionType::InterceptInput)
        && !has_permission(plugin_env, PermissionType::RunActionsAsUser)
    {
        return (
            PermissionStatus::Denied,
            Some(PermissionType::RunActionsAsUser),
        );
    }
    // A launch that tags its pane writes pane metadata, which `SetPaneMetadata` gates behind
    // `ChangeApplicationState`, on top of the `RunCommands` every agent request needs below.
    if let PluginCommand::AgentControl { request, .. } = command
        && serde_json::from_str::<yinz_types::agent::control::AgentRequest>(request).is_ok_and(
            |request| {
                matches!(
                    request,
                    yinz_types::agent::control::AgentRequest::Launch { request, .. }
                        if !request.metadata.is_empty()
                )
            },
        )
        && !has_permission(plugin_env, PermissionType::ChangeApplicationState)
    {
        return (
            PermissionStatus::Denied,
            Some(PermissionType::ChangeApplicationState),
        );
    }
    let children: &[yinz_types::multipane::MultipaneChild] = match command {
        PluginCommand::CreateMultipane(request) => &request.children,
        PluginCommand::ReplaceMultipaneChild(request) => std::slice::from_ref(&request.child),
        _ => &[],
    };
    for child in children {
        let permission = match child {
            yinz_types::multipane::MultipaneChild::Existing(_) => continue,
            yinz_types::multipane::MultipaneChild::Terminal(_) => PermissionType::RunCommands,
            yinz_types::multipane::MultipaneChild::Plugin { .. } => {
                PermissionType::OpenTerminalsOrPlugins
            },
        };
        if !plugin_env
            .permissions
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|permissions| permissions.contains(&permission))
        {
            return (PermissionStatus::Denied, Some(permission));
        }
    }
    // A syntax check of an inline source reads no file - the handler follows imports only in
    // `Semantic` mode - so it needs no permission.
    if let PluginCommand::CheckPlugin {
        mode: yinz_types::authoring::PluginCheckMode::Syntax,
        ..
    } = command
    {
        return (PermissionStatus::Granted, None);
    }
    // `None` is an explicit verdict from an exhaustive match — the command needs no permission —
    // never "not yet classified": a new variant fails to compile in
    // `yinz_plugin_protocol::command_permission`.
    let Some(permission) = command_permission(CommandType::from(command)) else {
        return (PermissionStatus::Granted, None);
    };

    if let Some(permissions) = plugin_env.permissions.lock().unwrap().as_ref()
        && permissions.contains(&permission)
    {
        return (PermissionStatus::Granted, None);
    }

    (PermissionStatus::Denied, Some(permission))
}
