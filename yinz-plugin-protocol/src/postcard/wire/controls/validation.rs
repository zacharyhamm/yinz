//! Structural target checks only. The host still resolves live panes, sessions,
//! permissions and confirmations under the acting client.
use super::*;
use command::PaneTarget;
use multipane::MultipaneChild;

fn launch(command: &command::CommandToRun) -> Result<()> {
    match &command.target {
        PaneTarget::Local => {},
        PaneTarget::Ssh { host } => {
            PaneTarget::ssh(host).map_err(anyhow::Error::msg)?;
        },
        PaneTarget::Bubblewrap { root } => {
            PaneTarget::bubblewrap(root).map_err(anyhow::Error::msg)?;
        },
    }
    ensure!(
        !command.remote_default_shell || command.target.is_remote(),
        "remote shell requires an SSH target"
    );
    Ok(())
}

fn child(value: &MultipaneChild) -> Result<()> {
    match value {
        MultipaneChild::Terminal(command) => {
            ensure!(
                command.remote_default_shell || !command.path.as_os_str().is_empty(),
                "empty multipane command"
            );
            launch(command)?;
        },
        MultipaneChild::Plugin { url, .. } => {
            ensure!(!url.trim().is_empty(), "empty plugin location")
        },
        MultipaneChild::Existing(_) => {},
    }
    Ok(())
}

fn request_id(id: &str) -> Result<()> {
    ensure!((1..=128).contains(&id.len()), "invalid session request ID");
    Ok(())
}

fn switch(request: &session::SwitchRequest) -> Result<()> {
    use session::{Destination, SwitchRequest::*};
    let machine = |destination: &Destination| -> Result<()> {
        if let Destination::Remote(host) = destination {
            ensure!(!host.trim().is_empty(), "missing remote host");
        }
        Ok(())
    };
    match request {
        Prepare { id, target } => {
            request_id(id)?;
            ensure!(!target.name.is_empty(), "missing switch target");
            ensure!(
                !target.saved || target.destination == Destination::CurrentServer,
                "saved session on another server"
            );
            machine(&target.destination)?;
        },
        ListRemote { id, host } | NewRemote { id, host, .. } => {
            request_id(id)?;
            ensure!(!host.trim().is_empty(), "missing remote host");
        },
        RemoveBookmark(bookmark) => machine(&bookmark.destination)?,
        AssignBookmark { bookmark, expected }
        | MoveBookmark {
            bookmark, expected, ..
        } => {
            machine(&bookmark.destination)?;
            if let Some(expected) = expected {
                machine(&expected.destination)?;
            }
        },
        Status(id) | Commit(id) | Cancel(id) => request_id(id)?,
        ListBookmarks | ManageBookmarks { .. } => {},
    }
    Ok(())
}

pub(super) fn validate(command: &PluginCommand) -> Result<()> {
    use PluginCommand::*;
    match command {
        GoToTab(position) => {
            ids::TabNumber::try_from(*position).map_err(anyhow::Error::msg)?;
        },
        ArrangePanes(tree) => tree.check_shape().map_err(anyhow::Error::msg)?,
        PaneTabs(tabs::PaneTabsCommand::Mount {
            layout, existing, ..
        }) => {
            layout.validate().map_err(anyhow::Error::msg)?;
            ensure!(*existing < layout.tabs.len(), "invalid existing pane tab");
            for tab in &layout.tabs {
                if let Some(path) = &tab.initial_cwd {
                    path.to_str().context("non-UTF-8 pane tab directory")?;
                }
            }
        },
        CreateMultipane(create) => {
            create.split.validate().map_err(anyhow::Error::msg)?;
            create.placement.validate().map_err(anyhow::Error::msg)?;
            ensure!(
                create.focus.is_none_or(|i| i < 2),
                "invalid multipane focus"
            );
            if let [MultipaneChild::Existing(a), MultipaneChild::Existing(b)] = &create.children {
                ensure!(a != b, "duplicate multipane child");
            }
            for item in &create.children {
                child(item)?;
            }
        },
        UpdateMultipane(update) => {
            d::validate_background_opacity(update.background_opacity)
                .map_err(anyhow::Error::msg)?;
            if let Some(split) = update.split {
                split.validate().map_err(anyhow::Error::msg)?;
            }
        },
        ReplaceMultipaneChild(replace) => {
            ensure!(replace.slot < 2, "invalid multipane slot");
            child(&replace.child)?;
        },
        ReplacePaneWithExistingPane(a, b, _) => ensure!(a != b, "cannot replace pane with itself"),
        GetPanePid { pane_id }
        | GetPaneRunningCommand { pane_id }
        | GetPaneCwd { pane_id }
        | SendSigkillToPaneId(pane_id)
        | SendSigintToPaneId(pane_id) => {
            ensure!(
                matches!(pane_id, d::PaneId::Terminal(_)),
                "expected a terminal pane"
            );
        },
        RunCommandInPane {
            pane_id, command, ..
        } => {
            ensure!(
                matches!(pane_id, d::PaneId::Terminal(_)),
                "expected a terminal pane"
            );
            launch(command)?;
        },
        OpenCommandPaneOverlay(cmd, placement, _) => {
            placement.validate().map_err(anyhow::Error::msg)?;
            launch(cmd)?;
        },
        OpenCommandPane(cmd, _)
        | OpenCommandPaneFloating(cmd, ..)
        | OpenCommandPaneInPlace(cmd, _)
        | OpenCommandPaneBackground(cmd, _)
        | OpenCommandPaneNearPlugin(cmd, _)
        | OpenCommandPaneInGitCheckoutNearPlugin(cmd, ..)
        | OpenCommandPaneFloatingNearPlugin(cmd, ..)
        | OpenCommandPaneInPlaceOfPlugin(cmd, ..)
        | OpenCommandPaneInNewTab(cmd, _)
        | OpenCommandPaneInPlaceOfPaneId(_, cmd, ..) => launch(cmd)?,
        SwitchSession(connection) => {
            if let Some(token) = &connection.tab_incarnation {
                ensure!(
                    connection.name.as_ref().is_some_and(|s| !s.is_empty()) && !token.is_empty(),
                    "missing confirmed session or tab incarnation"
                );
            }
            if let Some(position) = connection.tab_position {
                ids::TabNumber::try_from(position).map_err(anyhow::Error::msg)?;
            }
        },
        GetSessionInventory(id) => request_id(id)?,
        SwitchSessionDestination(request) => switch(request)?,
        KillConfirmedSessions(targets) => {
            for (name, run) in targets {
                ensure!(
                    !name.is_empty() && !run.is_empty(),
                    "missing session or run"
                );
            }
        },
        DeleteConfirmedSession(name, generation) => ensure!(
            !name.is_empty() && !generation.is_empty(),
            "missing session or generation"
        ),
        DisconnectConfirmedClients(ids) => {
            ensure!(ids.iter().all(|id| id.get() != 0), "invalid client")
        },
        WarpPaneToSession {
            to_session: name, ..
        }
        | WarpPaneFromSession {
            from_session: name, ..
        }
        | WarpTabToSession {
            to_session: name, ..
        }
        | WarpTabFromSession {
            from_session: name, ..
        } => {
            ensure!(!name.is_empty(), "missing transfer session");
        },
        AdoptOrphanedPane { host_id, .. } => ensure!(!host_id.is_empty(), "missing orphan host"),
        _ => {},
    }
    Ok(())
}
