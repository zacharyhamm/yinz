use super::pending_events::{
    replay_pending_pane_event, DeferredNavigation, DeferredTabSwitches, PendingEvents,
};
use yinz_bus::screen::{OverrideTabCleanup, ScreenInstruction, TabTarget};
use yinz_runtime::errors::prelude::*;
use yinz_types::internal_ids::TabId;
use yinz_types::internal_ids::TabNumber;
use yinz_types::internal_ids::TabPosition;

use super::{find_already_running_panes, Screen};
use crate::background_jobs::BackgroundJob;
use crate::panes::PaneId;
use crate::plugins::PluginInstruction;
use crate::pty::PtyInstruction;
use crate::route::NotificationEnd;
use crate::tab::{SuppressedPanes, Tab};
use crate::{ClientId, ServerInstruction};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use yinz_types::data::CommandOrPlugin;
use yinz_types::geometry::Direction;
use yinz_types::input::command::{RunCommand, TerminalAction};
use yinz_types::input::layout::{
    FloatingPaneLayout, Run, RunPluginLocation, SwapFloatingLayout, SwapTiledLayout, TabLayoutInfo,
    TiledPaneLayout,
};
use {yinz_types::data::Event, yinz_types::data::ModeInfo};

pub(super) struct TabTransition {
    destination: TabId,
    clients: Option<Vec<(ClientId, ModeInfo)>>,
    pub old_focus: Vec<(ClientId, Option<PaneId>)>,
}

struct TabSettlement {
    usable: Vec<TabId>,
    another_destination: bool,
    doomed: Vec<TabId>,
}

fn panes_closed_with_surviving_tab(
    tab: &Tab,
    excluded: Option<PaneId>,
    revealed: Option<PaneId>,
    transferred: &HashSet<PaneId>,
) -> HashSet<PaneId> {
    let stays = |id| Some(id) != excluded && !transferred.contains(&id);
    let mut closing = tab
        .get_all_pane_ids()
        .into_iter()
        .filter(|id| {
            stays(*id)
                && (Some(*id) == revealed
                    || tab.has_non_suppressed_pane_with_pid(id)
                    || tab.pane_is_stack_list_member(id))
        })
        .collect();
    tab.include_suppressed_behind(&mut closing, stays);
    closing
}

fn hidden_live_terminals(tab: &Tab) -> Vec<PaneId> {
    tab.get_all_pane_ids()
        .into_iter()
        .filter(|id| {
            matches!(id, PaneId::Terminal(_))
                && tab.get_pane_with_id(*id).is_some_and(|pane| {
                    !pane.selectable() && !pane.terminal().is_some_and(|term| term.exited())
                })
        })
        .collect()
}

fn is_layout_chrome(tab: &Tab, id: PaneId) -> bool {
    tab.get_pane_with_id(id).is_some_and(|pane| {
        !pane.selectable()
            && matches!(
                pane.invoked_with(),
                Some(Run::Plugin(plugin)) if plugin.get_run_plugin().is_some_and(|plugin| {
                    matches!(plugin.location, RunPluginLocation::Yinz(tag)
                        if matches!(tag.as_str(), "tab-bar" | "status-bar" | "compact-bar"))
                })
            )
    })
}

pub(super) enum TabSwitchPaneFocus {
    GroupMove(PaneId),
    Notification {
        pane_id: PaneId,
        float_if_hidden: bool,
    },
}

impl Screen {
    pub(super) fn new_tab_metadata_bytes(
        &self,
        tiled: Option<&TiledPaneLayout>,
        floating: &[FloatingPaneLayout],
    ) -> Result<usize> {
        let default = self.core.default_layout.template.as_ref();
        let empty = TiledPaneLayout::default();
        let tiled = tiled.or_else(|| default.map(|t| &t.0)).unwrap_or(&empty);
        let floating = if floating.is_empty() {
            default.map(|t| t.1.as_slice()).unwrap_or_default()
        } else {
            floating
        };
        yinz_runtime::plugin_location::validate_layout_plugins(
            Some(tiled),
            floating,
            &self.core.plugin_aliases,
        )?;
        yinz_types::input::layout::layout_metadata_bytes(tiled, floating).map_err(|e| anyhow!(e))
    }

    /// Switches the client to the tab called `tab_name`, creating it first when `create` is set
    /// and no tab has that name. A client that is not connected falls back to the first one. With
    /// nobody attached there is no one to switch, but the tab is still created.
    pub(super) fn go_to_or_create_tab_by_name(
        &mut self,
        tab_name: String,
        default_shell: Option<TerminalAction>,
        create: bool,
        client_id: Option<ClientId>,
        mut completion_tx: Option<NotificationEnd>,
        tab_switches: &mut DeferredTabSwitches,
    ) -> Result<()> {
        let existing = self
            .core
            .tabs
            .values()
            .find(|tab| tab.name() == tab_name)
            .map(|tab| tab.id());
        if existing.is_none() && !create {
            Self::fail_request(
                format!("Tab with name {tab_name} not found"),
                &mut completion_tx,
            );
            return Ok(());
        }
        let requester = client_id;
        let client_id = match client_id {
            None => None,
            Some(client_id) if self.core.active_tab_ids.contains_key(&client_id) => Some(client_id),
            Some(_) => self.core.active_tab_ids.keys().next().copied(),
        };
        if let Some(tab_id) = existing {
            if let Some(client_id) = client_id {
                self.go_to_tab_name(tab_name, client_id)?;
                self.render()?;
            }
            if (client_id.is_some() || create)
                && let Some(c) = completion_tx.as_mut()
            {
                c.set_affected_tab_id(tab_id)
            }
            return Ok(());
        }
        let Some(client) = client_id.or(requester) else {
            Self::fail_request(
                format!("Cannot create tab {tab_name}: no client asked for it"),
                &mut completion_tx,
            );
            return Ok(());
        };
        self.open_new_tab(
            None,
            default_shell,
            None,
            vec![],
            Some(tab_name),
            None,
            None,
            None,
            false,
            client_id.is_some(),
            client,
            completion_tx,
            tab_switches,
        )
    }

    /// Creates an empty tab and asks the plugin thread to fill it: the layout lands later as
    /// `ApplyLayout`. `None` swap layouts fall back to the default layout's.
    pub(super) fn open_new_tab(
        &mut self,
        cwd: Option<PathBuf>,
        default_shell: Option<TerminalAction>,
        layout: Option<TiledPaneLayout>,
        floating_panes_layout: Vec<FloatingPaneLayout>,
        tab_name: Option<String>,
        swap_tiled_layouts: Option<Vec<SwapTiledLayout>>,
        swap_floating_layouts: Option<Vec<SwapFloatingLayout>>,
        initial_panes: Option<Vec<CommandOrPlugin>>,
        block_on_first_terminal: bool,
        should_change_focus_to_new_tab: bool,
        client_id: ClientId,
        mut completion_tx: Option<NotificationEnd>,
        tab_switches: &mut DeferredTabSwitches,
    ) -> Result<()> {
        let aliases = &self.core.plugin_aliases;
        let default = &self.core.default_layout;
        let validation = yinz_runtime::plugin_location::validate_swaps(
            swap_tiled_layouts
                .as_deref()
                .unwrap_or(&default.swap_tiled_layouts),
            swap_floating_layouts
                .as_deref()
                .unwrap_or(&default.swap_floating_layouts),
            aliases,
        )
        .and_then(|()| {
            for pane in initial_panes.iter().flatten() {
                if let CommandOrPlugin::Plugin(plugin) = pane {
                    yinz_runtime::plugin_location::validate_binding(plugin, aliases)?;
                }
            }
            Ok(())
        });
        if let Err(error) = validation {
            self.report_layout_error(error.to_string(), client_id, &mut completion_tx);
            return Ok(());
        }
        if let Some(initial) = &initial_panes {
            let tiled = layout
                .as_ref()
                .or_else(|| default.template.as_ref().map(|t| &t.0));
            if let Err(error) = yinz_types::input::actions::validate_initial_panes(
                tiled.unwrap_or(&TiledPaneLayout::default()),
                initial,
            ) {
                self.report_layout_error(error.into(), client_id, &mut completion_tx);
                return Ok(());
            }
        }
        let bytes = match self
            .new_tab_metadata_bytes(layout.as_ref(), &floating_panes_layout)
            .and_then(|bytes| {
                self.check_metadata_capacity(bytes)?;
                Ok(bytes)
            }) {
            Ok(bytes) => bytes,
            Err(err) => {
                self.report_layout_error(err.to_string(), client_id, &mut completion_tx);
                return Ok(());
            },
        };
        let tab_index = self.get_new_tab_id();
        let client_id_for_new_tab = if should_change_focus_to_new_tab {
            Some(client_id)
        } else {
            None
        };
        let resolved_swap_layouts = (
            swap_tiled_layouts
                .unwrap_or_else(|| self.core.default_layout.swap_tiled_layouts.clone()),
            swap_floating_layouts
                .unwrap_or_else(|| self.core.default_layout.swap_floating_layouts.clone()),
        );
        self.new_tab(
            tab_index,
            resolved_swap_layouts,
            tab_name.clone(),
            client_id_for_new_tab,
        )?;
        self.assign_tab_group(tab_index, Some(client_id));
        if let Some(layout) = &layout {
            self.restore_tab_group(tab_index, layout);
        }
        let user_named = Screen::tab_name_is_users(tab_name.as_deref(), layout.as_ref());
        if let Some(tab) = self.core.tabs.get_mut(&tab_index) {
            tab.reserve_pending_metadata(bytes);
            tab.set_user_named(user_named);
        }
        self.core
            .bus
            .senders
            .send_to_plugin(PluginInstruction::NewTab(
                cwd,
                default_shell,
                layout,
                (!floating_panes_layout.is_empty()).then_some(floating_panes_layout),
                tab_index,
                initial_panes,
                block_on_first_terminal,
                should_change_focus_to_new_tab,
                client_id,
                Some(self.layout_completion(tab_index, completion_tx)?),
            ))?;
        if should_change_focus_to_new_tab {
            tab_switches.reserve_layout_focus(tab_index);
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn override_layout(
        &mut self,
        cwd: Option<PathBuf>,
        default_shell: Option<TerminalAction>,
        mut tab_layouts: Vec<TabLayoutInfo>,
        retain_existing_terminal_panes: bool,
        retain_existing_plugin_panes: bool,
        apply_only_to_focused_tab: bool,
        client_id: ClientId,
        mut completion_tx: Option<NotificationEnd>,
    ) -> Result<()> {
        for tab in &tab_layouts {
            if let Err(error) =
                yinz_runtime::plugin_location::validate_override(tab, &self.core.plugin_aliases)
            {
                self.report_layout_error(error.to_string(), client_id, &mut completion_tx);
                return Ok(());
            }
        }
        // Otherwise an empty session-wide override would mark every live tab as surplus.
        if tab_layouts.is_empty() {
            self.report_layout_error(
                "No tab layouts found, cannot override.".into(),
                client_id,
                &mut completion_tx,
            );
            return Ok(());
        }
        let focused_tab_id = if apply_only_to_focused_tab {
            tab_layouts.truncate(1);
            match self.get_active_tab(client_id) {
                Ok(tab) => Some(tab.id()),
                Err(e) => {
                    self.report_layout_error(
                        format!("Failed to override layout of active tab: {e:#}"),
                        client_id,
                        &mut completion_tx,
                    );
                    return Ok(());
                },
            }
        } else {
            None
        };

        let mut positions = HashSet::new();
        if tab_layouts
            .iter()
            .any(|tab| !positions.insert(tab.tab_index))
        {
            self.report_layout_error(
                "Cannot replace the same tab twice.".into(),
                client_id,
                &mut completion_tx,
            );
            return Ok(());
        }
        // Resolve all positions before creating or closing tabs changes their positions.
        let tab_layouts: Vec<_> = tab_layouts
            .into_iter()
            .map(|layout| {
                let id = focused_tab_id.or_else(|| self.get_tab_id_at_position(layout.tab_index));
                (id, layout)
            })
            .collect();
        let mut tabs_to_close: HashSet<TabId> = self.core.tabs.keys().copied().collect();
        let mut reserved = Vec::new();
        let mut processed_tab_layouts = Vec::new();
        for (tab_id, mut layout) in tab_layouts {
            let tab_id = match tab_id {
                Some(id) => id,
                None => {
                    // Reserve the ID before asynchronous plugin and PTY work starts.
                    let id = self.get_new_tab_id();
                    self.new_tab(
                        id,
                        (
                            layout.swap_tiled_layouts.clone().unwrap_or_default(),
                            layout.swap_floating_layouts.clone().unwrap_or_default(),
                        ),
                        layout.tab_name.clone(),
                        None,
                    )?;
                    reserved.push(id);
                    self.assign_tab_group(id, Some(client_id));
                    id
                },
            };
            tabs_to_close.remove(&tab_id);
            let tab = self
                .core
                .tabs
                .get_mut(&tab_id)
                .context("override tab is missing")?;
            let (tiled_to_ignore, floating_indices) =
                find_already_running_panes(&layout.tiled_layout, &layout.floating_layouts, tab);
            for run_instruction in tiled_to_ignore {
                layout.tiled_layout.ignore_run_instruction(run_instruction);
            }
            for idx in floating_indices {
                layout.floating_layouts[idx].already_running = true;
            }
            processed_tab_layouts.push((tab_id, layout));
        }

        self.core
            .bus
            .senders
            .send_to_plugin(PluginInstruction::OverrideLayout(
                cwd,
                default_shell,
                self.override_tab_cleanup(
                    processed_tab_layouts.iter().map(|(id, _)| *id),
                    reserved,
                    if apply_only_to_focused_tab {
                        vec![]
                    } else {
                        tabs_to_close.into_iter().collect()
                    },
                )?,
                processed_tab_layouts,
                retain_existing_terminal_panes,
                retain_existing_plugin_panes,
                client_id,
                completion_tx,
            ))?;
        Ok(())
    }

    pub(super) fn override_tab_cleanup(
        &self,
        targets: impl IntoIterator<Item = TabId>,
        reserved: Vec<TabId>,
        surplus: Vec<TabId>,
    ) -> Result<OverrideTabCleanup> {
        let lifetimes = targets
            .into_iter()
            .chain(surplus.iter().copied())
            .map(|id| {
                let tab = self.core.tabs.get(&id).context("missing override tab")?;
                Ok((id, tab.agent_tab_lifetime()))
            })
            .collect::<Result<_>>()?;
        Ok(OverrideTabCleanup {
            lifetimes,
            reserved,
            surplus,
        })
    }

    /// Attach the reservation to the work that crosses the plugin and PTY threads.
    /// Its completion may move to the blocking terminal before Screen sees it again.
    pub(super) fn layout_completion(
        &self,
        tab_id: TabId,
        completion: Option<NotificationEnd>,
    ) -> Result<NotificationEnd> {
        let tab = self
            .core
            .tabs
            .get(&tab_id)
            .context("missing reserved layout tab")?;
        let mut completion = completion.unwrap_or_else(NotificationEnd::detached);
        completion.layout_tab = Some(Box::new(yinz_bus::route::LayoutReservation {
            lifetime: tab.agent_tab_lifetime(),
            adoption: None,
        }));
        Ok(completion)
    }

    pub(super) fn get_new_tab_id(&self) -> TabId {
        if let Some(id) = self.core.tabs.keys().last() {
            TabId::new(id.get() + 1)
        } else {
            TabId::new(0)
        }
    }

    /// Gets a tab by its stable ID (BTreeMap key).
    ///
    /// Use this when you have a tab ID from active_tab_ids, tab_history, or tab.id.
    pub(super) fn get_tab_by_id(&self, id: TabId) -> Option<&Tab> {
        self.core.tabs.get(&id)
    }

    /// Gets a mutable tab by its stable ID (BTreeMap key).
    pub(super) fn get_tab_by_id_mut(&mut self, id: TabId) -> Option<&mut Tab> {
        self.core.tabs.get_mut(&id)
    }

    /// Whether any tab is still waiting for its layout to land. A tab is pending from its
    /// creation until `apply_layout` runs for it; until then its pane count and geometry are
    /// provisional, and instructions that move clients between tabs wait for it. Asked of the
    /// tabs themselves, so a tab made off the `NewTab` instruction - for a warped or an agent
    /// pane - counts too, and a pending tab closed before its layout lands stops counting.
    pub(super) fn has_pending_tabs(&self) -> bool {
        self.core.tabs.values().any(Tab::is_pending)
    }

    /// Lets what was typed during startup through once the initial tabs are laid out. Judged from
    /// the tabs themselves after every instruction, so that however an initial tab fails to
    /// come - its layout refused, its panes not spawned, the tab closed while it was loading -
    /// nobody's typing waits for it.
    pub(super) fn settle_initial_layout(&self) {
        use std::sync::atomic::Ordering;
        let senders = &self.core.bus.senders;
        // Acquire: the server sets this flag last, so seeing it set means the other is seen set too.
        if senders.initial_layout_pending.load(Ordering::Acquire)
            && !senders.initial_tabs_pending.load(Ordering::Acquire)
            && !self.has_pending_tabs()
        {
            senders
                .initial_layout_pending
                .store(false, Ordering::Release);
        }
    }

    /// Gets the tab holding `pane_id`, if any.
    ///
    /// "Find the tab containing this pane, then act on it" is the single most repeated shape in
    /// the screen thread; before this existed it was spelled out as a `for` loop over
    /// `has_pane_with_pid` at eighty-odd sites.
    pub(super) fn tab_containing_pane(&self, pane_id: PaneId) -> Option<&Tab> {
        self.core.tab_containing_pane(pane_id)
    }

    /// The stable id of the tab holding `pane_id`.
    pub(super) fn tab_id_containing_pane(&self, pane_id: PaneId) -> Option<TabId> {
        self.tab_containing_pane(pane_id).map(|tab| tab.id())
    }

    /// The display position of the tab holding `pane_id`, for the callers that go on to look the
    /// tab up by position rather than by id.
    pub(super) fn tab_position_containing_pane(&self, pane_id: PaneId) -> Option<TabPosition> {
        self.tab_containing_pane(pane_id).map(|tab| tab.position())
    }

    /// The mutable half of [`Screen::tab_containing_pane`].
    pub(super) fn tab_containing_pane_mut(&mut self, pane_id: PaneId) -> Option<&mut Tab> {
        self.core.tab_containing_pane_mut(pane_id)
    }

    /// The tab holding `pane_id` as an overlay, if any.
    ///
    /// Separate from `tab_containing_pane_mut` because the suppress/unsuppress instructions have
    /// to tell the two apart: an overlay is hidden in place, whereas a tab pane is extracted into
    /// `suppressed_panes`, and running an overlay through the second would drop the kind and
    /// coordinates that make it one.
    pub(super) fn tab_containing_overlay(&self, pane_id: PaneId) -> Option<&Tab> {
        self.core
            .tabs
            .values()
            .find(|tab| tab.pane_is_overlay(pane_id))
    }

    pub(super) fn tab_containing_overlay_mut(&mut self, pane_id: PaneId) -> Option<&mut Tab> {
        self.core
            .tabs
            .values_mut()
            .find(|tab| tab.pane_is_overlay(pane_id))
    }

    /// Reports a pane id that matched no tab, both to the log and to a CLI client waiting on the
    /// instruction. The `None` arm of nearly every `tab_containing_pane_mut` lookup.
    pub(super) fn report_pane_not_found(
        pane_id: PaneId,
        completion_tx: &mut Option<NotificationEnd>,
    ) {
        Self::fail_request(format!("Pane with id {pane_id:?} not found"), completion_tx);
    }

    /// The same, for a tab id that names no tab.
    pub(super) fn report_tab_not_found(tab_id: TabId, completion_tx: &mut Option<NotificationEnd>) {
        Self::fail_request(format!("Tab with id {tab_id} not found"), completion_tx);
    }

    /// Says `message` in the log and, with exit status 1, on the completion.
    pub(super) fn fail_request(message: String, completion_tx: &mut Option<NotificationEnd>) {
        log::error!("{message}");
        if let Some(completion_tx) = completion_tx.as_mut() {
            completion_tx.set_exit_status(1);
            completion_tx.set_error_message(message);
        }
    }

    /// Refuse a pane- or tab-targeted instruction whose target kind none of its producers sends,
    /// as a missing pane is reported: an error naming the operation and the kind goes to the log
    /// and, with exit status 1, to the completion.
    pub(super) fn refuse_target(
        operation: &str,
        kind: &str,
        completion_tx: &mut Option<NotificationEnd>,
    ) {
        let message = format!("{operation} does not accept a {kind} target");
        log::error!("{message}");
        if let Some(completion_tx) = completion_tx.as_mut() {
            completion_tx.set_exit_status(1);
            completion_tx.set_error_message(message);
        }
    }

    /// Gets a mutable tab by its display position (0-based).
    pub(super) fn get_tab_by_position_mut(&mut self, position: TabPosition) -> Option<&mut Tab> {
        self.core
            .tabs
            .values_mut()
            .find(|t| t.position() == position)
    }

    /// Gets the stable ID of the tab at the given display position.
    ///
    /// Use this to convert position → ID for BTreeMap lookups.
    pub(super) fn get_tab_id_at_position(&self, position: TabPosition) -> Option<TabId> {
        self.core
            .tabs
            .values()
            .find(|t| t.position() == position)
            .map(|t| t.id())
    }

    /// Gets the display position of the tab with the given ID.
    ///
    /// Use this to convert ID → position for user-facing operations.
    pub(super) fn get_tab_position_by_id(&self, id: TabId) -> Option<TabPosition> {
        self.core.tabs.get(&id).map(|t| t.position())
    }

    fn move_clients_from_closed_tab(
        &mut self,
        client_ids_and_mode_infos: Vec<(ClientId, ModeInfo)>,
    ) -> Result<()> {
        let err_context = || "failed to move clients from closed tab".to_string();

        if self.core.tabs.is_empty() {
            Err::<(), _>(anyhow!(
                "No tabs left, cannot move clients: {:?} from closed tab",
                client_ids_and_mode_infos
            ))
            .with_context(err_context)
            .non_fatal();

            return Ok(());
        }
        let first_tab_index = self
            .core
            .tabs
            .values()
            .find(|tab| !tab.is_pending() && tab.has_selectable_panes())
            .or_else(|| self.core.tabs.values().find(|tab| !tab.is_pending()))
            .map(|tab| tab.id())
            .context("screen contained no tabs")
            .with_context(err_context)?;
        let mut destination_tab_ids = HashSet::new();
        for (client_id, client_mode_info) in client_ids_and_mode_infos {
            // The tab it was on before, then the first one there is. `active_tab_ids` is written
            // only once a tab has actually taken the client: the two have to agree, and a client
            // pointed at a tab that did not take it receives no frames and reaches nothing.
            let group_destination = self.closed_tab_group_destination(client_id);
            let client_tab_history = self.core.tab_history.entry(client_id).or_default();
            let previous_tab = group_destination
                .or_else(|| client_tab_history.pop())
                .filter(|id| {
                    self.core
                        .tabs
                        .get(id)
                        .is_some_and(|tab| !tab.is_pending() && tab.has_selectable_panes())
                });
            let candidates = previous_tab
                .into_iter()
                .chain(std::iter::once(first_tab_index));
            let mode_info = Some(client_mode_info);
            let mut landed = false;
            for candidate in candidates {
                let Some(tab) = self.core.tabs.get_mut(&candidate) else {
                    continue;
                };
                if tab.is_pending() {
                    continue;
                }
                match tab.add_client(client_id, mode_info.clone()) {
                    Ok(()) => {
                        self.update_client_tab_focus(client_id, candidate);
                        destination_tab_ids.insert(candidate);
                        landed = true;
                        break;
                    },
                    // Kept, rather than consumed, so the next candidate is offered the mode the
                    // client left with rather than the tab's default.
                    Err(e) => Err::<(), _>(e)
                        .with_context(|| {
                            format!("tab {candidate} would not take client {client_id}")
                        })
                        .non_fatal(),
                }
            }
            if !landed {
                // Nothing took it, so leaving a stale entry behind would strand it. Dropped
                // instead: `Screen::add_client` rebuilds the mapping from scratch on a reattach.
                log::error!("no tab would take client {client_id} from the closed tab");
                self.core.active_tab_ids.remove(&client_id);
            }
        }
        self.active_tabs_changed();
        // The plugins in a tab a client just landed in last heard about that client's
        // mode when it left, if ever - `update_input_modes` only covers the connected
        // clients, and the ones that just arrived were not among them until now.
        for destination_tab_id in destination_tab_ids {
            if let Some(destination_tab) = self.core.tabs.get_mut(&destination_tab_id) {
                destination_tab
                    .update_input_modes()
                    .with_context(err_context)?;
            }
        }
        Ok(())
    }

    /// Give a closed tab's surviving suppressed chains to a tab that is still here.
    ///
    /// Parked panes and the panes behind them move together, keeping their restoration
    /// links and queued respawns. Chains whose stand-ins close stay in `teardown_tab`.
    fn move_suppressed_panes_from_closed_tab(
        &mut self,
        suppressed_panes: SuppressedPanes,
        pending_respawns: HashMap<PaneId, (RunCommand, bool)>,
    ) -> Result<()> {
        let err_context = || "Failed to move suppressed panes from closed tab";
        let first_tab_index = self
            .core
            .tabs
            .values()
            .find(|tab| !tab.is_pending() && tab.has_selectable_panes())
            .or_else(|| self.core.tabs.values().find(|tab| !tab.is_pending()))
            .map(|tab| tab.id())
            .context("screen contains no tabs")
            .with_context(err_context)?;
        let destination = self
            .core
            .tabs
            .get_mut(&first_tab_index)
            .with_context(err_context)?;
        destination.add_suppressed_panes(suppressed_panes);
        for (pane_id, entry) in pending_respawns {
            destination.restore_pending_respawn(pane_id, entry);
        }
        Ok(())
    }

    /// Give a closed tab's overlays to a tab that is still here.
    ///
    /// An overlay belongs to a `Tab` but is drawn over the whole session surface, and agent
    /// keeps a session's worth of conversation in one. Closing the tab it happens to be sitting
    /// on is not a request to throw that away - so `close_tab_by_id` extracts them
    /// and they land here.
    ///
    /// **Where they land is where the user lands.** `client` is the lowest-numbered client of
    /// the tab that closed, and `move_clients_from_closed_tab` has already written its
    /// destination into `active_tab_ids` - so reading it back is how the overlays follow the
    /// user with no visible second hop.
    ///
    /// Following the *client* rather than a neighbouring tab position is also the only answer
    /// agent cannot recover from getting wrong. `log_and_report_session_state` reports the panes
    /// before the tabs, so agent's `on_panes` has already set `own_tab_index` to wherever we put
    /// it by the time `on_tabs` asks `overlay::tab_to_follow` - which then sees a pane that is
    /// where it belongs and asks for nothing. A pane left on a tab nobody is on therefore stays
    /// there, unseen, until somebody wanders onto that tab.
    ///
    /// With no client to follow - a background tab closed by `CloseTab` with a `Position`
    /// target, or a cli action - the lowest surviving tab id, which is the rule
    /// [`Screen::move_suppressed_panes_from_closed_tab`] uses for the same situation.
    ///
    /// A panel that had a client's keys **keeps them**: `close_tab_by_id` extracts it while that
    /// client is still on the closing tab, so the keyboard goes where the user goes. Only a panel
    /// carried after its client switched tabs - agent following a tab switch itself - arrives
    /// unfocused (`OverlayPanes::take_container`). A modal normally closes with its tab because
    /// re-homing it unfocused would block keyboard input to the other overlays.
    fn move_overlay_panes_from_closed_tab(
        &mut self,
        overlay_panes: Vec<crate::tab::OverlayTransfer>,
        client: Option<ClientId>,
    ) {
        if overlay_panes.is_empty() {
            return;
        }
        let destination_tab_id = client
            .and_then(|client_id| self.core.active_tab_ids.get(&client_id).copied())
            .filter(|tab_id| {
                self.core
                    .tabs
                    .get(tab_id)
                    .is_some_and(|tab| !tab.is_pending())
            })
            .or_else(|| {
                self.core
                    .tabs
                    .values()
                    .find(|tab| !tab.is_pending() && tab.has_selectable_panes())
                    .map(|tab| tab.id())
            })
            .or_else(|| {
                self.core
                    .tabs
                    .values()
                    .find(|tab| !tab.is_pending())
                    .map(|tab| tab.id())
            });

        // Collected rather than closed in place: `close_homeless_pane` needs `&mut self` and the
        // destination tab is borrowed from `self` for the length of the loop. The same ordering
        // `break_multiple_panes_to_tab_with_id` keeps, and for the same reason - dropping a
        // `Box<dyn Pane>` without tearing it down first destroys the pane silently.
        let mut homeless = vec![];
        match destination_tab_id.and_then(|tab_id| self.get_tab_by_id_mut(tab_id)) {
            Some(destination) => {
                for container in overlay_panes {
                    destination.accept_overlay_container(container);
                }
            },
            // Unreachable: the caller only extracts overlays when a tab survives, and nothing
            // between there and here removes one. Handled anyway rather than dropped, because a
            // dropped overlay is a plugin that stops existing with nothing told about it.
            None => {
                log::error!("No tab left to re-home a closed tab's overlays into; closing them");
                homeless.extend(
                    overlay_panes
                        .iter()
                        .flat_map(|container| container.pane_ids()),
                );
            },
        }
        for pane_id in homeless {
            self.close_homeless_pane(pane_id);
        }
    }

    pub(super) fn begin_tab_transition(
        &mut self,
        client: ClientId,
        destination: TabId,
    ) -> TabTransition {
        let source = self.core.active_tab_ids.get(&client).copied();
        let affected: Vec<_> = if self.core.session_is_mirrored {
            self.core
                .connected_clients
                .borrow()
                .iter()
                .copied()
                .collect()
        } else {
            vec![client]
        };
        let old_focus = affected
            .iter()
            .map(|id| (*id, self.get_active_pane_id(id)))
            .collect();
        // Draining the tab forgets the terminal and coordinates of each press.
        for &id in &affected {
            if self.core.grid_press_epochs.contains_key(&id) {
                self.interrupt_grid_gesture(id);
            }
        }
        let clients = source
            .and_then(|source| self.core.tabs.get_mut(&source))
            .map(|tab| {
                let clients = tab.drain_connected_clients(if self.core.session_is_mirrored {
                    None
                } else {
                    Some(vec![client])
                });
                if tab.has_no_connected_clients() {
                    tab.visible(false)
                        .context("failed to hide departed tab")
                        .non_fatal();
                }
                clients
            });
        // Leave the shared overlay with any remaining viewers. After the last client detaches,
        // it can follow without carrying the departing clients' keyboard focus.
        let overlay = source
            .and_then(|source| self.core.tabs.get(&source))
            .filter(|tab| tab.has_no_connected_clients())
            .and_then(|tab| {
                tab.pane_tabs_infos().find(|info| {
                    info.overlay_group
                        && tab
                            .get_pane_info(info.pane_id)
                            .is_some_and(|pane| !pane.focus.is_suppressed)
                })
            });
        if let Some(info) = overlay
            .filter(|_| source != Some(destination) && self.core.tabs.contains_key(&destination))
        {
            self.break_multiple_panes_to_tab_with_id(
                vec![info.pane_id],
                destination,
                false,
                client,
            )
            .context("failed to move overlay tab group")
            .non_fatal();
        }
        if clients.is_some() || self.core.session_is_mirrored {
            for id in affected {
                self.update_client_tab_focus(id, destination);
            }
        }
        TabTransition {
            destination,
            clients,
            old_focus,
        }
    }

    pub(super) fn finish_tab_transition(
        &mut self,
        transition: &mut TabTransition,
        direction: Option<Direction>,
    ) -> Result<()> {
        let result = self.attach_transition_clients(transition, direction);
        // Assign modal ownership after every affected client's destination focus is known.
        // A failed attachment can also leave the active mapping changed.
        self.active_tabs_changed();
        result
    }

    fn attach_transition_clients(
        &mut self,
        transition: &mut TabTransition,
        direction: Option<Direction>,
    ) -> Result<()> {
        if let Some(clients) = transition.clients.take() {
            let tab = self
                .core
                .tabs
                .get_mut(&transition.destination)
                .context("failed to find destination tab")?;
            let arriving_clients: Vec<_> = clients.iter().map(|(client, _)| *client).collect();
            tab.add_multiple_clients(clients)
                .context("failed to attach clients")?;
            tab.visible(true)
                .context("failed to show destination tab")?;
            if tab.has_stack_lists() {
                for client in arriving_clients {
                    tab.request_client_repaint(client, true);
                }
            }
            if let Some(direction) = direction {
                for (client, _) in &transition.old_focus {
                    tab.focus_pane_on_edge(direction, *client);
                }
            }
        }
        Ok(())
    }

    pub(super) fn active_tabs_changed(&mut self) {
        self.dismiss_stale_command_palettes();
        self.assign_permission_modals();
        self.permission_surfaces_changed();
    }

    pub(super) fn update_client_tab_focus(&mut self, client_id: ClientId, new_tab_index: TabId) {
        if let Some(group) = self
            .core
            .tab_group_ids
            .get(&new_tab_index)
            .and_then(|id| self.core.tab_groups.get_mut(id))
        {
            group.preferred = Some(new_tab_index);
        }
        if let Some(old_active_index) = self.core.active_tab_ids.insert(client_id, new_tab_index) {
            if old_active_index != new_tab_index {
                self.close_command_palette(client_id);
                self.repaint_after_leaving_tab(client_id, old_active_index, new_tab_index);
            }
            let client_tab_history = self.core.tab_history.entry(client_id).or_default();
            client_tab_history.retain(|&e| e != new_tab_index);
            client_tab_history.push(old_active_index);
        }
        self.clear_bell_for_focused_pane(client_id);
    }

    /// Clear and repaint the tab a client is switching *to*, if something would otherwise stay on
    /// its host terminal outside what that tab paints.
    ///
    /// A floating pane can be placed - or dragged - onto the tab bar or the status bar, which no
    /// pane's grid owns. The tab being left stops rendering the moment its last client is gone,
    /// which is right: the pane belongs to that tab. But the tab being entered renders diff-based,
    /// so if nothing in it changed it emits nothing and the pane stays on the host terminal over a
    /// tab it is not in.
    ///
    /// The same goes for a tab narrower or shorter than the client's terminal because a smaller
    /// viewer pins it: nothing paints that margin, so the last tab's cells would stay there. This
    /// is judged from the terminal rather than the tab being left, which may already be closed. A
    /// tab about to grow pays one needless clear, and one about to shrink clears when it resizes.
    fn repaint_after_leaving_tab(
        &mut self,
        client_id: ClientId,
        left_tab_id: TabId,
        entered_tab_id: TabId,
    ) {
        let left_tab_painted_outside_viewport = self
            .core
            .tabs
            .get(&left_tab_id)
            .is_some_and(|tab| tab.has_floating_panes_outside_viewport());
        let client_size = self.core.client_sizes.get(&client_id).copied();
        let Some(tab) = self.core.tabs.get_mut(&entered_tab_id) else {
            return;
        };
        let tab_size = tab.get_display_area();
        let leaves_a_margin =
            client_size.is_some_and(|size| size.cols > tab_size.cols || size.rows > tab_size.rows);
        if left_tab_painted_outside_viewport || leaves_a_margin {
            tab.request_client_repaint(client_id, true);
        }
    }

    /// User tab navigation may reveal parked work; automatic relocation must not.
    pub(super) fn navigate_to_tab(
        &mut self,
        position: TabPosition,
        direction: Option<Direction>,
        update_mode_infos: bool,
        client_id: ClientId,
    ) -> Result<()> {
        let same_tab = self
            .get_active_tab(client_id)
            .is_ok_and(|tab| tab.position() == position);
        if let Some(tab_id) = self.get_tab_id_at_position(position) {
            self.size_empty_tab_for_arrival(tab_id, client_id)
                .context("failed to size tab for arriving client")
                .non_fatal();
        }
        if let Some(tab) = self
            .core
            .tabs
            .values_mut()
            .find(|tab| tab.position() == position)
        {
            let recovered = match tab
                .recover_suppressed_terminal_for_navigation(client_id)
                .context("failed to recover hidden terminal on tab navigation")
            {
                Ok(recovered) => recovered,
                Err(error) => {
                    Err::<(), _>(error).non_fatal();
                    return Ok(());
                },
            };
            // Switching to the current tab returns early, but recovery still needs publishing.
            if recovered && same_tab {
                self.log_and_report_session_state()
                    .context("failed to publish recovered tab")?;
                return self.render().context("failed to render recovered tab");
            }
        }
        self.switch_active_tab(position, direction, update_mode_infos, client_id)
    }

    /// A helper function to switch to a new tab at specified position.
    pub(super) fn switch_active_tab(
        &mut self,
        new_tab_pos: TabPosition,
        should_change_pane_focus: Option<Direction>,
        update_mode_infos: bool,
        client_id: ClientId,
    ) -> Result<()> {
        self.switch_active_tab_with_pane_focus(
            new_tab_pos,
            should_change_pane_focus,
            update_mode_infos,
            client_id,
            None,
        )
    }

    pub(super) fn switch_active_tab_with_pane_focus(
        &mut self,
        new_tab_pos: TabPosition,
        should_change_pane_focus: Option<Direction>,
        update_mode_infos: bool,
        client_id: ClientId,
        pane_to_focus: Option<TabSwitchPaneFocus>,
    ) -> Result<()> {
        let err_context = || {
            format!(
            "Failed to switch to active tab at position {new_tab_pos} for client id: {client_id:?}"
        )
        };

        if let Some(new_tab) = self
            .core
            .tabs
            .values()
            .find(|t| t.position() == new_tab_pos)
        {
            match self.get_active_tab(client_id) {
                Ok(current_tab) => {
                    // If new active tab is same as the current one, do nothing.
                    if current_tab.position() == new_tab_pos {
                        return Ok(());
                    }

                    let current_tab_index = current_tab.id();
                    let new_tab_index = new_tab.id();
                    let destination_focus =
                        if matches!(pane_to_focus, Some(TabSwitchPaneFocus::Notification { .. }))
                            && !self.core.session_is_mirrored
                        {
                            self.notification_tab_focus(new_tab_index)
                        } else {
                            vec![]
                        };
                    let mut transition = self.begin_tab_transition(client_id, new_tab_index);
                    self.finish_tab_transition(&mut transition, should_change_pane_focus)
                        .with_context(err_context)?;
                    match pane_to_focus {
                        Some(TabSwitchPaneFocus::GroupMove(pane)) => self
                            .get_active_tab_mut(client_id)
                            .with_context(err_context)?
                            .focus_pane_with_id(pane, false, false, client_id)
                            .context("focus pane after switching tabs")?,
                        Some(TabSwitchPaneFocus::Notification {
                            pane_id,
                            float_if_hidden,
                        }) => {
                            // A parked target needs room in the arriving client's viewport.
                            self.recompute_tab_size(new_tab_index)
                                .with_context(err_context)
                                .non_fatal();
                            self.focus_notification_target_in_tab(
                                new_tab_index,
                                pane_id,
                                float_if_hidden,
                                client_id,
                            );
                        },
                        None => {},
                    }
                    if update_mode_infos && let Some(tab) = self.core.tabs.get_mut(&new_tab_index) {
                        tab.update_input_modes().with_context(err_context)?;
                    }

                    // Clear tab bell notification for the newly active tab
                    if let Some(new_tab) = self.core.tabs.get_mut(&new_tab_index) {
                        let tab_id = new_tab.id();
                        new_tab.clear_tab_bell_notification();
                        self.core
                            .bus
                            .senders
                            .send_to_background_jobs(BackgroundJob::StopFlashTabBell(tab_id))
                            .context("stop the focused tab's bell")
                            .non_fatal();
                    }

                    // Switching resizes both tabs now. An incomplete reflow retries on the frame
                    // scheduled below, so it must neither strand the other tab nor abandon a
                    // switch that has already moved the clients.
                    self.recompute_tab_size(current_tab_index)
                        .with_context(err_context)
                        .non_fatal();
                    if !matches!(pane_to_focus, Some(TabSwitchPaneFocus::Notification { .. })) {
                        self.recompute_tab_size(new_tab_index)
                            .with_context(err_context)
                            .non_fatal();
                    }
                    // Before the report below, which has the new tab's plugins draw.
                    self.ready_tab_for_viewers(new_tab_index);
                    self.await_first_plugin_frames(new_tab_index);

                    self.log_and_report_session_state()
                        .with_context(err_context)?;
                    for (affected_client_id, old_pane_id) in transition.old_focus {
                        let new_pane_id = self.get_active_pane_id(&affected_client_id);
                        if let (Some(old), Some(new)) = (old_pane_id, new_pane_id) {
                            self.report_key_passthrough_state(affected_client_id, old, new);
                        }
                        self.sync_scroll_mode_on_focus(affected_client_id)
                            .non_fatal();
                    }
                    self.publish_notification_focus_changes(destination_focus);
                    return self.render().with_context(err_context);
                },
                Err(err) => Err::<(), _>(err).with_context(err_context).non_fatal(),
            }
        }
        Ok(())
    }

    /// A helper function to switch to a new tab with specified name. Return true if tab [name] has
    /// been created, else false.
    pub(super) fn switch_active_tab_name(
        &mut self,
        name: String,
        client_id: ClientId,
    ) -> Result<bool> {
        match self.core.tabs.values().find(|t| t.name() == name) {
            Some(new_tab) => {
                self.navigate_to_tab(new_tab.position(), None, true, client_id)?;
                Ok(true)
            },
            None => Ok(false),
        }
    }

    /// Sets this [`Screen`]'s active [`Tab`] to the next tab.
    pub fn switch_tab_next(
        &mut self,
        should_change_pane_focus: Option<Direction>,
        update_mode_infos: bool,
        client_id: ClientId,
    ) -> Result<()> {
        let err_context = || format!("failed to switch to next tab for client {client_id}");

        let client_id = if self.get_active_tab(client_id).is_ok() {
            Some(client_id)
        } else {
            self.get_first_client_id()
        };

        if let Some(client_id) = client_id {
            match self.get_active_tab(client_id) {
                Ok(active_tab) => {
                    let new_tab_pos = self
                        .adjacent_group_tab(active_tab.id(), true)
                        .unwrap_or(active_tab.position());
                    return self.navigate_to_tab(
                        new_tab_pos,
                        should_change_pane_focus,
                        update_mode_infos,
                        client_id,
                    );
                },
                Err(err) => Err::<(), _>(err).with_context(err_context).non_fatal(),
            }
        }
        Ok(())
    }

    /// Sets this [`Screen`]'s active [`Tab`] to the previous tab.
    pub fn switch_tab_prev(
        &mut self,
        should_change_pane_focus: Option<Direction>,
        update_mode_infos: bool,
        client_id: ClientId,
    ) -> Result<()> {
        let err_context = || format!("failed to switch to previous tab for client {client_id}");

        let client_id = if self.get_active_tab(client_id).is_ok() {
            Some(client_id)
        } else {
            self.get_first_client_id()
        };

        if let Some(client_id) = client_id {
            match self.get_active_tab(client_id) {
                Ok(active_tab) => {
                    let new_tab_pos = self
                        .adjacent_group_tab(active_tab.id(), false)
                        .unwrap_or(active_tab.position());

                    return self.navigate_to_tab(
                        new_tab_pos,
                        should_change_pane_focus,
                        update_mode_infos,
                        client_id,
                    );
                },
                Err(err) => Err::<(), _>(err).with_context(err_context).non_fatal(),
            }
        }
        Ok(())
    }

    pub fn go_to_tab(&mut self, tab_index: TabNumber, client_id: ClientId) -> Result<()> {
        self.navigate_to_tab(tab_index.position(), None, true, client_id)
    }

    pub fn go_to_tab_name(&mut self, name: String, client_id: ClientId) -> Result<bool> {
        self.switch_active_tab_name(name, client_id)
    }

    fn tab_settlement(
        &self,
        projected: Option<(TabId, PaneId, &HashSet<PaneId>)>,
    ) -> TabSettlement {
        let projection = |tab: &Tab| projected.filter(|(id, _, _)| *id == tab.id());
        let selectable = |tab: &Tab| match projection(tab) {
            Some((_, owner, _)) => tab.has_selectable_panes_after_single_close(owner),
            None => tab.has_selectable_panes(),
        };
        let has_live_terminal = |tab: &Tab| match projection(tab) {
            Some((_, _, leaving)) => tab.has_live_terminal_except(|id| leaving.contains(&id)),
            None => tab.has_live_terminal(),
        };
        let usable: Vec<TabId> = self
            .core
            .tabs
            .values()
            .filter(|tab| {
                !tab.is_pending()
                    && selectable(tab)
                    && !self.core.deferred_tab_closes.contains(&tab.id())
            })
            .map(|tab| tab.id())
            .collect();
        let another_destination = usable
            .iter()
            .any(|id| Some(*id) != self.core.replacement_tab);
        let doomed: Vec<TabId> = self
            .core
            .tabs
            .values()
            .filter(|tab| {
                !tab.is_pending()
                    && (self.core.deferred_tab_closes.contains(&tab.id())
                        || (!tab.is_waiting_for_agent_pane()
                            && !self.warp.tabs_awaiting_pane.contains_key(&tab.id())
                            && !selectable(tab)
                            && (!has_live_terminal(tab)
                                || usable.is_empty()
                                || (self.core.replacement_pending && !another_destination))))
            })
            .map(|tab| tab.id())
            .collect();
        TabSettlement {
            usable,
            another_destination,
            doomed,
        }
    }

    /// Background requests must also account for hidden work that settlement could reap.
    pub(super) fn settlement_after_close_risks_other_panes(
        &self,
        source: TabId,
        pane: PaneId,
    ) -> bool {
        self.settlement_risks_other_panes(source, pane, &HashSet::from([pane]), false)
    }

    pub(super) fn settlement_after_move_risks_source_panes(
        &self,
        source: TabId,
        owner: PaneId,
    ) -> bool {
        let leaving = self.core.tabs[&source].members_for_agent_move(owner);
        self.settlement_risks_other_panes(source, owner, &leaving, true)
    }

    fn settlement_risks_other_panes(
        &self,
        source: TabId,
        pane: PaneId,
        leaving: &HashSet<PaneId>,
        source_only: bool,
    ) -> bool {
        let TabSettlement { usable, doomed, .. } =
            self.tab_settlement(Some((source, pane, leaving)));
        // A pending layout or a replacement that has yet to open cannot guarantee a destination.
        let has_destination = self
            .core
            .tabs
            .values()
            .any(|tab| !tab.is_pending() && !doomed.contains(&tab.id()));
        doomed
            .into_iter()
            .filter(|id| !source_only || *id == source)
            .any(|id| {
                let tab = &self.core.tabs[&id];
                let panes = tab.get_all_pane_ids();
                if panes
                    .iter()
                    .any(|id| !leaving.contains(id) && matches!(id, PaneId::Terminal(_)))
                {
                    return true;
                }
                let plugins_to_protect = || {
                    panes.iter().copied().filter(|id| {
                        !leaving.contains(id)
                            && matches!(id, PaneId::Plugin(_))
                            && !is_layout_chrome(tab, *id)
                    })
                };
                if !has_destination {
                    return plugins_to_protect().next().is_some();
                }
                let excluded = (source == id).then_some(pane);
                let revealed = excluded.and_then(|pane| tab.pane_revealed_by_single_close(pane));
                let (transferred, _) =
                    self.panes_transferred_at_teardown(tab, excluded, revealed, !usable.is_empty());
                let closing =
                    panes_closed_with_surviving_tab(tab, excluded, revealed, &transferred);
                plugins_to_protect().any(|id| closing.contains(&id))
            })
    }

    fn guarded_panes(&self, preserve_guards: bool) -> impl Iterator<Item = PaneId> + '_ {
        self.core
            .quit_notices
            .iter()
            .filter_map(move |(&plugin, notice)| {
                (preserve_guards && notice.guard).then_some(PaneId::Plugin(plugin))
            })
    }

    /// Dismissible overlays follow the user. Modals stay with their tab unless they guard quit.
    fn overlays_to_transfer(
        &self,
        tab: &Tab,
        preserve_guards: bool,
        original_slot: impl Fn(PaneId) -> PaneId,
        pane_in_slot: impl Fn(PaneId) -> Option<PaneId>,
    ) -> Vec<PaneId> {
        let mut overlays: Vec<_> = tab
            .get_all_pane_ids()
            .into_iter()
            .filter(|&id| {
                tab.overlay_placement_for(id)
                    .is_some_and(|placement| !placement.is_modal())
            })
            .filter_map(&pane_in_slot)
            .collect();
        overlays.extend(
            self.guarded_panes(preserve_guards)
                .filter(|&id| {
                    tab.overlay_placement_for(original_slot(id))
                        .is_some_and(|placement| placement.is_modal())
                })
                .filter(|&id| pane_in_slot(original_slot(id)) == Some(id)),
        );
        overlays
    }

    /// Project the layout after the single-pane close and the guard parking done by teardown.
    fn panes_transferred_at_teardown(
        &self,
        tab: &Tab,
        excluded: Option<PaneId>,
        revealed: Option<PaneId>,
        preserve_guards: bool,
    ) -> (HashSet<PaneId>, HashSet<yinz_types::pane_tabs::PaneTabsId>) {
        let original_slot = |id| {
            if Some(id) == revealed {
                excluded.unwrap_or(id)
            } else {
                id
            }
        };
        let parked: HashSet<_> = self
            .guarded_panes(preserve_guards)
            .filter(|&id| tab.overlay_placement_for(original_slot(id)).is_none())
            .chain(hidden_live_terminals(tab))
            .filter(|&id| Some(id) != excluded)
            .map(|id| tab.pane_owner_for_extraction(id))
            .filter(|id| {
                tab.has_pane_with_pid(id) && tab.multipane_info(original_slot(*id)).is_none()
            })
            .collect();
        let pane_in_slot = |id| {
            let pane = if Some(id) == excluded { revealed? } else { id };
            (!parked.contains(&pane)).then_some(pane)
        };
        let mut transferred: HashSet<_> = self
            .overlays_to_transfer(tab, preserve_guards, original_slot, pane_in_slot)
            .into_iter()
            .flat_map(|id| {
                tab.multipane_info(original_slot(id))
                    .map(|container| container.children.map(Some))
                    .unwrap_or([Some(original_slot(id)), None])
                    .into_iter()
                    .flatten()
                    .filter_map(pane_in_slot)
            })
            .collect();
        let groups = tab.include_overlay_dependents(&mut transferred, |id| {
            Some(id) != excluded && Some(id) != revealed && !parked.contains(&id)
        });
        transferred.extend(parked);
        (transferred, groups)
    }

    pub(super) fn metadata_bytes_after_tab_close(&self, tab: &Tab) -> Result<usize> {
        let (transferred, groups) = self.panes_transferred_at_teardown(tab, None, None, false);
        let closing = panes_closed_with_surviving_tab(tab, None, None, &transferred);
        tab.relocated_metadata_bytes(&closing, &groups)
            .map_err(|e| anyhow!(e))
    }

    /// Settle tab lifetime after each instruction. Pending layouts are never destinations.
    /// Hidden-only tabs survive beside a usable tab; only quit guards require a replacement.
    /// Keep replacement identity after loading so natural exits hold instead of respawning.
    pub(crate) fn settle_tabs(&mut self) -> Result<()> {
        if self.migration_blocks_normal_work() {
            return Ok(());
        }
        let err_context = "failed to settle tabs";
        for (client, tab_id) in &self.core.active_tab_ids {
            if let Some(tab) = self.core.tabs.get_mut(tab_id) {
                tab.ensure_selectable_focus(*client).context(err_context)?;
            }
        }
        let TabSettlement {
            usable,
            another_destination,
            doomed,
        } = self.tab_settlement(None);
        if !usable.is_empty() {
            self.warp.departures_delivered = None;
        } else if self.warp.in_flight_pane_warps > 0 {
            return Ok(());
        }
        // Relocate clients from retained hidden-work tabs. Teardown uses tab history for closing tabs.
        if let Some(destination) = usable.first().copied() {
            let stranded: Vec<_> = self
                .core
                .active_tab_ids
                .iter()
                .filter_map(|(client, id)| {
                    self.core
                        .tabs
                        .get(id)
                        .filter(|tab| {
                            !tab.is_pending()
                                && !self.warp.tabs_awaiting_pane.contains_key(id)
                                && !tab.has_selectable_panes()
                                && !doomed.contains(id)
                        })
                        .map(|_| *client)
                })
                .collect();
            for client in stranded {
                let position = self.core.tabs[&destination].position();
                self.switch_active_tab(position, None, true, client)
                    .context(err_context)?;
            }
        }
        if doomed.is_empty() {
            self.core.replacement_pending = false;
            return Ok(());
        }
        if usable.is_empty() {
            // A pending user, plugin, adopted or replacement tab is not a destination yet.
            if self.has_pending_tabs() || !self.warp.tabs_awaiting_pane.is_empty() {
                return Ok(());
            }
            if self.core.replacement_pending && self.core.replacement_tab.is_some() {
                // A layout with no usable pane must not cause an endless spawn loop.
                self.core.replacement_pending = false;
            } else if self.quit_is_guarded() {
                if let Some(client_id) = self.core.active_tab_ids.keys().copied().min() {
                    self.open_replacement_tab(client_id).context(err_context)?;
                }
                return Ok(());
            }
        }
        let confirm = self.core.replacement_pending && !another_destination;
        // A client can detach while its replacement loads; keep the confirmation for reattach.
        if confirm && self.quit_is_guarded() && self.core.active_tab_ids.is_empty() {
            return Ok(());
        }
        self.core.replacement_pending = false;
        for tab_id in doomed {
            self.teardown_tab(tab_id, !usable.is_empty(), None)
                .context(err_context)?;
        }
        if confirm
            && self.quit_is_guarded()
            && let Some(client_id) = self.core.active_tab_ids.keys().copied().min()
        {
            self.confirm_quit(client_id, true, None)
                .context(err_context)
                .non_fatal();
        }
        Ok(())
    }

    /// Open the tab that stands in for the session's emptied last tab: the default layout with
    /// the configured shell, built for `client_id` the way a `NewTab` action's would be. The
    /// emptied tabs are closed by `settle_tabs` once this one has applied its layout.
    fn open_replacement_tab(&mut self, client_id: ClientId) -> Result<()> {
        let err_context = || format!("failed to open a replacement tab for client {client_id}");
        let tab_id = self.get_new_tab_id();
        let swap_layouts = (
            self.core.default_layout.swap_tiled_layouts.clone(),
            self.core.default_layout.swap_floating_layouts.clone(),
        );
        self.new_tab(tab_id, swap_layouts, None, Some(client_id))
            .with_context(err_context)?;
        self.core.replacement_tab = Some(tab_id);
        self.core.replacement_pending = true;
        self.core
            .bus
            .senders
            .send_to_plugin(PluginInstruction::NewTab(
                None,
                self.core.default_shell_action.clone(),
                None,
                None,
                tab_id,
                None,
                false,
                false, // settlement moves clients only if this replacement is still needed
                client_id,
                Some(self.layout_completion(tab_id, None)?),
            ))
            .with_context(err_context)
    }

    /// A move applies to the loaded set of tabs. Resolve focused targets when
    /// the move runs, and keep explicit targets in stable ID space throughout.
    pub(super) fn handle_move_tab(
        &mut self,
        tab: TabTarget,
        direction: Direction,
        mut completion: Option<NotificationEnd>,
        pending: &mut PendingEvents,
    ) -> Result<()> {
        match (tab, direction) {
            (TabTarget::Position(_) | TabTarget::Number(_), _) => {
                Self::refuse_target("MoveTab", tab.kind(), &mut completion);
                return Ok(());
            },
            (TabTarget::Focused(_), Direction::Up | Direction::Down) => {
                Self::refuse_target(
                    &format!("MoveTab {direction:?}"),
                    tab.kind(),
                    &mut completion,
                );
                return Ok(());
            },
            (TabTarget::Id(id), _) if self.get_tab_by_id(id).is_none() => {
                Self::report_tab_not_found(id, &mut completion);
                return Ok(());
            },
            _ if self.has_pending_tabs() => {
                pending.tab_switches.defer(ScreenInstruction::MoveTab {
                    tab,
                    direction,
                    completion,
                });
                return Ok(());
            },
            (TabTarget::Focused(client), Direction::Left) => {
                self.move_active_tab_to_left(client)?
            },
            (TabTarget::Focused(client), Direction::Right) => {
                self.move_active_tab_to_right(client)?
            },
            (TabTarget::Id(id), direction) => self.move_tab_by_id(id, direction)?,
        }
        self.render()?;
        Ok(())
    }

    pub(super) fn apply_deferred_navigation(&mut self, pending: &mut PendingEvents) -> Result<()> {
        let mut result = Ok(());
        for event in pending.tab_switches.take() {
            match event {
                DeferredNavigation::LayoutFocus(_, None) => {},
                DeferredNavigation::LayoutFocus(tab_id, Some(client_id))
                | DeferredNavigation::Switch(tab_id, client_id) => {
                    if self.core.bus.senders.session.owns_attachment(client_id)
                        && let Some(position) = self.get_tab_position_by_id(tab_id)
                    {
                        // Continue replay so each waiter receives its completion.
                        result = result.and(if matches!(event, DeferredNavigation::Switch(..)) {
                            self.navigate_to_tab(position, None, true, client_id)
                        } else {
                            self.switch_active_tab(position, None, true, client_id)
                        });
                    }
                },
                DeferredNavigation::Instruction(event) => {
                    replay_pending_pane_event(self, *event, pending).non_fatal();
                },
            }
        }
        result
    }

    pub(super) fn replacement_exit_command(&self, pane_id: PaneId) -> Option<RunCommand> {
        let tab = self.tab_containing_pane(pane_id)?;
        if tab.stands_in_for_a_pane(pane_id).is_some() {
            return None;
        }
        if Some(tab.id()) != self.core.replacement_tab && tab.multipane_info(pane_id).is_none() {
            return None;
        }
        if !matches!(pane_id, PaneId::Terminal(_)) || !tab.has_pane_with_pid(&pane_id) {
            return None;
        }
        tab.pane_run_command(pane_id)
            .or_else(|| match &self.core.default_shell_action {
                Some(TerminalAction::RunCommand(command)) => Some(command.clone()),
                _ => Some(RunCommand {
                    command: crate::pty::get_default_shell(),
                    ..Default::default()
                }),
            })
    }

    pub(super) fn request_close_tab(
        &mut self,
        tab_id: TabId,
        client_id: Option<ClientId>,
        completion: &mut Option<NotificationEnd>,
    ) -> Result<()> {
        if !self.core.tabs.contains_key(&tab_id) {
            return Ok(());
        }
        // A refusal is an answer, not an error: an error from a focused close ends the thread.
        if self.refuse_guarded_tab_close(&[tab_id], client_id, completion) {
            return Ok(());
        }
        let client_id = client_id.or_else(|| self.get_first_client_id());
        let has_destination = self.core.tabs.values().any(|other| {
            other.id() != tab_id && !other.is_pending() && other.has_selectable_panes()
        });
        if !has_destination {
            if self.quit_is_guarded() {
                if let Some(client_id) = client_id {
                    self.confirm_quit(client_id, true, None)?;
                }
                return Ok(());
            }
            if self.has_pending_tabs() {
                self.core.deferred_tab_closes.insert(tab_id);
                return Ok(());
            }
        }
        self.close_tab_by_id(tab_id)
    }

    pub(super) fn close_tab_by_id(&mut self, tab_id: TabId) -> Result<()> {
        // Keep clients and preserved panes attached until relocation has a loaded destination.
        // Pending sources still close immediately so failed layouts cannot block settlement.
        if self
            .core
            .tabs
            .get(&tab_id)
            .is_some_and(|tab| !tab.is_pending())
            && self.core.tabs.len() > 1
            && self
                .core
                .tabs
                .values()
                .all(|tab| tab.id() == tab_id || tab.is_pending())
        {
            self.core.deferred_tab_closes.insert(tab_id);
            return Ok(());
        }
        self.teardown_tab(tab_id, false, None)
    }

    pub(super) fn teardown_tab(
        &mut self,
        tab_id: TabId,
        preserve_guards: bool,
        layout_failure: Option<(ClientId, &str)>,
    ) -> Result<()> {
        let err_context = || format!("failed to close tab at index {tab_id:?}");
        let moved_away = self.moved_away();

        let closing_panes = self
            .core
            .tabs
            .get(&tab_id)
            .map(|tab| tab.get_all_pane_ids())
            .unwrap_or_default();
        for pane in closing_panes {
            self.retain_closed_agent(pane, std::time::Instant::now());
        }
        let departing: Vec<_> = self
            .core
            .grid_press_epochs
            .keys()
            .copied()
            .filter(|id| self.core.active_tab_ids.get(id) == Some(&tab_id))
            .collect();
        for id in departing {
            self.interrupt_grid_gesture(id);
        }
        let mut tab_to_close = self.core.tabs.remove(&tab_id).with_context(err_context)?;
        // Revoke tab-bound reservations before PTY cleanup can record a generic pane closure.
        // Controller stacks are revalidated against the controller after pane relocation.
        for (terminal, reservation) in &self.core.managed_reservations {
            if reservation.placement.tab_id == tab_id
                && reservation.placement.stack_controller.is_none()
                && let Some(gate) = self.core.bus.senders.launches.gate(*terminal)
            {
                gate.revoke(yinz_types::agent::launch::LaunchReason::DestinationClosed);
            }
        }
        self.core.tabs_needing_reflow.remove(&tab_id);
        if self.core.departed_followed_tab_id == Some(tab_id) {
            self.core.departed_followed_tab_id = self.core.tabs.keys().next().copied();
            for watcher in self.core.watcher_clients.values_mut() {
                watcher.set_force_render();
            }
        }
        self.core.deferred_tab_closes.remove(&tab_id);
        self.cancel_pending_adoption(tab_id);
        self.warp.cancel_tab(tab_id);
        // Overlays keep their placement through the existing overlay relocation path.
        for id in self.guarded_panes(preserve_guards) {
            if !tab_to_close.pane_is_overlay(id) {
                tab_to_close.suppress_pane(id, None);
            }
        }
        for id in hidden_live_terminals(&tab_to_close) {
            tab_to_close.suppress_pane(id, None);
        }
        let mut pane_ids = tab_to_close.get_all_pane_ids();

        // The same treatment, and for a stronger reason: an overlay is drawn over the whole
        // session surface rather than inside this tab, and agent keeps a session's worth of
        // conversation in one. Taken out here so that the teardown below - `PaneClosed`, the
        // subscriber notification, and the `CloseTab` that ends in `PluginInstruction::Unload` -
        // never names them, and re-homed further down once it is known where the clients went.
        //
        // Only when a tab survives: with none left the session is ending anyway (see the
        // `Render(None)` below), and an overlay extracted with nowhere to go would be a plugin
        // left running with no pane and nothing told about it.
        let overlay_panes: Vec<_> = if self.core.tabs.is_empty() {
            vec![]
        } else {
            self.overlays_to_transfer(&tab_to_close, preserve_guards, |id| id, Some)
                .into_iter()
                .filter_map(|id| tab_to_close.take_overlay_container(id))
                .collect()
        };
        // With no destination left, every pane closes, including parked panes and overlays.
        let closing: HashSet<_> = if self.core.tabs.is_empty() {
            pane_ids.iter().copied().collect()
        } else {
            panes_closed_with_surviving_tab(&tab_to_close, None, None, &HashSet::new())
        };
        let mut suppressed_panes = tab_to_close.extract_suppressed_panes();
        suppressed_panes.retain(|id, _| !closing.contains(id));
        pane_ids.retain(|id| closing.contains(id));
        let suppressed_respawns = suppressed_panes
            .keys()
            .filter_map(|pane_id| {
                tab_to_close
                    .take_pending_respawn(*pane_id)
                    .map(|entry| (*pane_id, entry))
            })
            .collect();
        // The plugins going down with the tab take what they had to say about a quit with them,
        // as they do when closed one at a time (`ScreenInstruction::ClosePane`). Left behind, a
        // guard nothing could lift would keep the session from ever ending.
        for p_id in &pane_ids {
            self.cleanup_closed_pane_state(*p_id);
        }
        // Remove the closed tab from the history used by `toggle_tab`.
        for history in self.core.tab_history.values_mut() {
            history.retain(|id| *id != tab_id);
        }
        if self.core.replacement_tab == Some(tab_id) {
            self.core.replacement_tab = None;
        }

        self.core
            .bus
            .senders
            .send_to_plugin(PluginInstruction::Update(
                pane_ids
                    .iter()
                    .copied()
                    .map(|p_id| (None, None, Event::PaneClosed(p_id)))
                    .collect(),
            ))
            .context("notify plugins of panes closed with their tab")
            .non_fatal();

        // Notify pane render subscribers of each closed pane
        for p_id in &pane_ids {
            self.notify_pane_closed_to_subscribers(*p_id);
        }

        // below we don't check the result of sending the CloseTab instruction to the pty thread
        // because this might be happening when the app is closing, at which point the pty thread
        // has already closed and this would result in an error
        self.core
            .bus
            .senders
            .send_to_pty(PtyInstruction::CloseTab(pane_ids))
            .with_context(err_context)
            .non_fatal();
        if self.core.tabs.is_empty() {
            self.refresh_agent_worktrees();
            self.prune_tab_groups();
            self.core.active_tab_ids.clear();
            self.active_tabs_changed();
            if self.migration_blocks_normal_work() {
                return Ok(());
            }
            let instruction = match layout_failure {
                Some((client_id, cause)) if !self.core.opening_layout_landed => {
                    ServerInstruction::OpeningLayoutFailed {
                        client_id,
                        cause: cause.to_owned(),
                    }
                },
                _ if moved_away => ServerInstruction::SessionMovedAway,
                _ => ServerInstruction::Render(None),
            };
            self.core
                .bus
                .senders
                .send_to_server(instruction)
                .with_context(err_context)
        } else {
            let client_mode_infos_in_closed_tab = tab_to_close.drain_connected_clients(None);
            // The client the overlays follow. Lowest id rather than first: `connected_clients` is
            // a `HashSet`, so "first" is not a stable answer and the panes would land somewhere
            // else from one run to the next.
            let overlay_client = client_mode_infos_in_closed_tab
                .iter()
                .map(|(client_id, _)| *client_id)
                .min();
            // Reconcile final live membership even if a relocation fails. Scanning
            // during cleanup would evict cached roots for panes still in transit.
            let relocated = self
                .move_clients_from_closed_tab(client_mode_infos_in_closed_tab)
                .and_then(|()| {
                    self.move_suppressed_panes_from_closed_tab(
                        suppressed_panes,
                        suppressed_respawns,
                    )
                })
                .map(|()| self.move_overlay_panes_from_closed_tab(overlay_panes, overlay_client));
            self.refresh_agent_worktrees();
            relocated.with_context(err_context)?;
            // Belt and braces, and it has to come before the visibility pass below.
            // `move_clients_from_closed_tab` only ever hears about the clients
            // `drain_connected_clients` handed it, so a client the closing tab did not count as
            // connected would keep an `active_tab_ids` entry naming a tab that no longer exists -
            // and every later instruction for it would be dropped by `active_tab!`, with no frame
            // ever rendered for it either. `Tab::add_client` is total now, so this should find
            // nothing; it says so loudly if it does.
            //
            // Before `visible_tab_indices`, because that set is what tells a tab it is on screen
            // and what sizes it: a client re-homed after it was computed would land in a tab whose
            // plugins are still holding the `visible(false)` `Screen::remove_client` gave them when
            // its last client left, and nothing would correct that until the next tab switch.
            self.reconcile_client_tabs().with_context(err_context)?;
            self.prune_tab_groups();
            let visible_tab_indices: HashSet<TabId> =
                self.core.active_tab_ids.values().copied().collect();
            for t in self.core.tabs.values_mut() {
                if visible_tab_indices.contains(&t.id()) {
                    t.set_force_render();
                    t.visible(true).with_context(err_context)?;
                }
                if t.position() > tab_to_close.position() {
                    t.set_position(TabPosition::new(t.position().get() - 1));
                }
            }
            // Incomplete reflows retry on the frame scheduled below; the clients have already
            // moved, so one must neither strand the other tabs nor take the session down.
            for tab_id in visible_tab_indices {
                self.recompute_tab_size(tab_id)
                    .with_context(err_context)
                    .non_fatal();
                self.ready_tab_for_viewers(tab_id);
                self.await_first_plugin_frames(tab_id);
            }
            self.log_and_report_session_state()
                .with_context(err_context)?;
            self.render().with_context(err_context)
        }
    }

    /// Put right any client whose tab and whose tab's client list disagree.
    ///
    /// The two halves have to hold together: `Screen::active_tab_ids` says which tab a client
    /// sees and types into, and `Tab::connected_clients` is what that tab renders for and routes
    /// input to. A client that names a tab which has been removed, or one that does not count
    /// it, receives no frames and reaches nothing - and nothing repairs either state short of a
    /// reattach, which is what made it look like the whole session had hung.
    ///
    /// `move_clients_from_closed_tab` only ever hears about the clients
    /// `drain_connected_clients` handed it, so this is the backstop for the ones it cannot see.
    /// With `Tab::add_client` total it should find nothing; it says so loudly if it does.
    fn reconcile_client_tabs(&mut self) -> Result<()> {
        let stranded: Vec<ClientId> = self
            .core
            .active_tab_ids
            .iter()
            .filter(|(client_id, tab_id)| {
                self.core
                    .tabs
                    .get(tab_id)
                    .map(|tab| !tab.has_connected_client(client_id))
                    .unwrap_or(true)
            })
            .map(|(client_id, _)| *client_id)
            .collect();
        if stranded.is_empty() {
            return Ok(());
        }
        log::error!("clients {stranded:?} were left with no tab to render into; re-homing them");
        // The mode the client is actually in, not the default: it was stranded mid-session and
        // may well have been in Scroll or Locked, and `Screen::mode_info` is the map
        // `change_mode` writes on every change. The default is only for a client with no entry.
        let mode_infos: Vec<(ClientId, ModeInfo)> = stranded
            .into_iter()
            .map(|client_id| {
                let mode_info = self
                    .core
                    .mode_info
                    .get(&client_id)
                    .cloned()
                    .unwrap_or_else(|| self.core.default_mode_info.clone());
                (client_id, mode_info)
            })
            .collect();
        self.move_clients_from_closed_tab(mode_infos)
    }

    // Closes the client_id's focused tab
    pub fn close_tab(
        &mut self,
        client_id: ClientId,
        completion: &mut Option<NotificationEnd>,
    ) -> Result<()> {
        let err_context = || format!("failed to close tab for client {client_id:?}");

        let client_id = self.client_to_act_for(client_id);

        match client_id {
            Some(client_id) => {
                let active_tab_index = *self
                    .core
                    .active_tab_ids
                    .get(&client_id)
                    .with_context(err_context)?;
                self.request_close_tab(active_tab_index, Some(client_id), completion)
                    .with_context(err_context)
            },
            None => Ok(()),
        }
    }
}
