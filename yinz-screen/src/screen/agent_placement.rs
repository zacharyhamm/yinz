//! Identify agent command panes and resolve explicit managed launch destinations.

use yinz_types::data::AGENT_PANE_CONTEXT;
use yinz_types::input::layout::Run;
use yinz_types::internal_ids::TabId;
use yinz_types::pane_id::PaneId;

use super::Screen;
use crate::ClientId;

/// Detect both plugin-marked agent panes and commands for known agent providers.
pub(super) fn is_agent_spawn(invoked_with: Option<&Run>) -> bool {
    let Some(Run::Command(run_command)) = invoked_with else {
        return false;
    };
    let marked = run_command
        .originating_plugin
        .as_ref()
        .is_some_and(|plugin| plugin.context.contains_key(AGENT_PANE_CONTEXT));
    marked
        || yinz_types::agent::kind_from_program_and_args(&run_command.command, &run_command.args)
            .is_some()
}

impl Screen {
    /// The tab a "focused tab" request from `client_id` would act on, resolved the way the
    /// `ClientId` arm in `thread_main` resolves it: this client's active tab if it is attached,
    /// else the first attached client's, else the first tab there is. A `yinz run` or a warp
    /// request is a client of its own with no screen, which is why the fallbacks exist.
    pub(super) fn tab_a_client_is_looking_at(&self, client_id: ClientId) -> Option<TabId> {
        self.connected_client_to_act_for(client_id)
            .and_then(|client_id| self.core.active_tab_ids.get(&client_id).copied())
            .or_else(|| self.core.tabs.keys().next().copied())
    }

    /// The attached client a "focused" action from `client_id` acts for: `client_id` if it is
    /// attached, else the first client that is.
    pub(super) fn connected_client_to_act_for(&self, client_id: ClientId) -> Option<ClientId> {
        if self.core.active_tab_ids.contains_key(&client_id) {
            Some(client_id)
        } else {
            self.get_first_client_id()
        }
    }
}

impl Screen {
    pub(super) fn resolve_launch_tab(
        &mut self,
        mut placement: yinz_types::agent::control::AgentPlacement,
        invoked_with: Option<Run>,
        client_id: ClientId,
        originating_pane: Option<PaneId>,
        launch: &yinz_bus::agent_launch::LaunchGate,
    ) -> Result<yinz_bus::route::AgentTabPlacement, String> {
        use yinz_types::agent::{control::AgentPlacement, launch::LaunchReason};
        if matches!(placement, AgentPlacement::Suppressed(None)) {
            // Resolve current pane ownership on Screen; headless plugins use the client tab.
            placement = AgentPlacement::Suppressed(
                originating_pane
                    .and_then(|pane| self.tab_id_containing_pane(pane))
                    .or_else(|| self.tab_a_client_is_looking_at(client_id)),
            );
        }
        let mut controller_ref = None;
        if let AgentPlacement::ControllerRef { reference, stack } = &placement {
            let (pane, tab) = self
                .resolve_controller_destination(reference)
                .map_err(|reason| {
                    launch.revoke(reason);
                    format!("cannot resolve controller pane: {reason:?}")
                })?;
            controller_ref = Some(reference.clone());
            placement = if *stack {
                AgentPlacement::ControllerStack(pane)
            } else {
                AgentPlacement::Tab(tab)
            };
        }
        let rejection = launch.snapshot().revoked.or_else(|| {
            if placement.validate().is_err() {
                return Some(LaunchReason::InvalidRequest);
            }
            let tab_id = match &placement {
                AgentPlacement::NewTabGroup if !self.tab_groups_enabled() => {
                    return Some(LaunchReason::InvalidRequest);
                },
                AgentPlacement::NewTabInGroup(group) => {
                    let open = self.core.tabs.keys().any(|tab| {
                        self.core.tab_group_ids.get(tab) == Some(group)
                            && !self.core.deferred_tab_closes.contains(tab)
                    });
                    return (!open).then_some(LaunchReason::RequestedGroupClosed);
                },
                AgentPlacement::ControllerStack(pane) => match self.tab_id_containing_pane(*pane) {
                    Some(tab) => Some(tab),
                    None => return Some(LaunchReason::ControllerClosed),
                },
                AgentPlacement::Tab(tab) | AgentPlacement::Suppressed(Some(tab)) => Some(*tab),
                AgentPlacement::Suppressed(None) => self.tab_a_client_is_looking_at(client_id),
                _ => return None,
            };
            tab_id
                .is_none_or(|tab| {
                    !self.core.tabs.contains_key(&tab)
                        || self.core.deferred_tab_closes.contains(&tab)
                })
                .then_some(LaunchReason::DestinationClosed)
        });
        if let Some(reason) = rejection {
            launch.revoke(reason);
            return Err(format!("agent destination rejected: {reason:?}"));
        }
        let result = self
            .resolve_agent_tab(placement, invoked_with, client_id)
            .map(|mut destination| {
                destination.controller_ref = controller_ref;
                destination
            });
        match &result {
            Ok(destination) => launch.destination(destination.clone()),
            Err(_) => {
                // Unexpected creation/layout errors can have effects. Retain an uncertain
                // receipt rather than invent a resource-free validation rejection.
                launch.revoke(LaunchReason::HistoryUnavailable);
                launch.cleanup_unknown();
            },
        }
        result
    }

    pub(super) fn resolve_controller_destination(
        &self,
        reference: &yinz_types::internal_ids::SupervisorId,
    ) -> Result<(PaneId, TabId), yinz_types::agent::launch::LaunchReason> {
        use yinz_agent_control::host::AgentHost;
        use yinz_types::agent::launch::LaunchReason;
        let pane = self
            .core
            .resolve_pane_ref(reference)
            .map_err(|error| {
                log::error!("cannot resolve controller pane: {error:#}");
                LaunchReason::HistoryUnavailable
            })?
            .ok_or(LaunchReason::ControllerClosed)?;
        let tab = self
            .tab_id_containing_pane(pane)
            .ok_or(LaunchReason::ControllerClosed)?;
        Ok((pane, tab))
    }

    fn reserve_new_agent_tab(
        &mut self,
        invoked_with: Option<Run>,
        client_id: ClientId,
        name: Option<String>,
        group: Option<u32>,
    ) -> Result<TabId, String> {
        let id = self
            .new_tab_for_adopted_pane(invoked_with, client_id, false, true)
            .map_err(|error| format!("cannot create agent tab: {error:#}"))?;
        if let Some(group) = group {
            self.core.tab_group_ids.insert(id, group);
        }
        if let Some(tab) = self.core.tabs.get_mut(&id) {
            // The pane arrives after the tab's layout lands; hold its slot.
            tab.reserve_for_late_agent_pane();
            if let Some(name) = name {
                tab.set_name(name);
                tab.set_user_named(true);
            }
        }
        Ok(id)
    }

    pub(super) fn resolve_agent_tab(
        &mut self,
        placement: yinz_types::agent::control::AgentPlacement,
        invoked_with: Option<Run>,
        client_id: ClientId,
    ) -> Result<yinz_bus::route::AgentTabPlacement, String> {
        use yinz_types::agent::control::AgentPlacement;
        placement.validate().map_err(str::to_owned)?;
        let stack_controller = match placement {
            AgentPlacement::ControllerStack(pane) => Some(pane),
            _ => None,
        };
        let (tab_id, created) = match placement {
            AgentPlacement::ControllerStack(pane) => (
                self.tab_id_containing_pane(pane)
                    .ok_or("controller pane does not exist")?,
                false,
            ),
            AgentPlacement::Tab(id) | AgentPlacement::Suppressed(Some(id)) => {
                if let Some(tab) = self.core.tabs.get_mut(&id) {
                    tab.set_agent_tab_cleanup_allowed(false);
                }
                (id, false)
            },
            AgentPlacement::Suppressed(None) => {
                let id = self
                    .tab_a_client_is_looking_at(client_id)
                    .ok_or("no current tab for suppressed agent")?;
                if let Some(tab) = self.core.tabs.get_mut(&id) {
                    tab.set_agent_tab_cleanup_allowed(false);
                }
                (id, false)
            },
            AgentPlacement::NewTab(name) => (
                self.reserve_new_agent_tab(invoked_with, client_id, name, None)?,
                true,
            ),
            AgentPlacement::NewTabInGroup(group) => (
                self.reserve_new_agent_tab(invoked_with, client_id, None, Some(group))?,
                true,
            ),
            AgentPlacement::NewTabGroup => {
                let group = self.next_group_id().map_err(|error| error.to_string())?;
                let tab = self.reserve_new_agent_tab(invoked_with, client_id, None, None)?;
                self.start_tab_group(group, tab, None);
                (tab, true)
            },
            AgentPlacement::ControllerRef { .. } => {
                return Err("unresolved controller reference".into())
            },
            AgentPlacement::Automatic => {
                return Err("automatic placement does not reserve a tab".into())
            },
        };
        if self.core.deferred_tab_closes.contains(&tab_id) {
            return Err(format!("tab {tab_id} is closing"));
        }
        let tab = self
            .core
            .tabs
            .get(&tab_id)
            .ok_or_else(|| format!("tab {tab_id} does not exist"))?;
        Ok(yinz_bus::route::AgentTabPlacement {
            tab_id,
            lifetime: tab.agent_tab_lifetime(),
            created,
            controller_ref: None,
            stack_controller,
        })
    }

    pub(super) fn cleanup_agent_tab(
        &mut self,
        placement: &yinz_bus::route::AgentTabPlacement,
    ) -> bool {
        if placement.lifetime.upgrade().is_none() {
            return true;
        }
        let owned_empty = placement.created
            && self.core.tabs.get(&placement.tab_id).is_some_and(|tab| {
                tab.owns_agent_tab_lifetime(&placement.lifetime)
                    && tab.agent_tab_cleanup_allowed()
                    && !tab.is_pending()
                    && tab.get_all_pane_ids().is_empty()
            });
        owned_empty
            && self
                .close_tab_by_id(placement.tab_id)
                .map_err(|error| {
                    log::error!("cannot remove empty agent tab: {error:#}");
                    error
                })
                .is_ok()
            && !self.core.tabs.contains_key(&placement.tab_id)
    }
}
