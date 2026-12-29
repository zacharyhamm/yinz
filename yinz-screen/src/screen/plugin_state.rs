use unicode_width::UnicodeWidthStr;
use yinz_runtime::errors::prelude::*;
use yinz_tile_utils::ellipsize;
use yinz_types::internal_ids::SessionName;
use yinz_types::internal_ids::TabId;
use yinz_types::pane_id::PaneId;
use yinz_types::tab_bar::TabTitle;

use super::{Screen, ScreenInstruction};
use crate::background_jobs::BackgroundJob;
use crate::plugins::{PluginInstruction, CLI_EVENTS_ONLY_TARGET};
use crate::tab::Tab;
use crate::ClientId;
use std::collections::{BTreeMap, HashMap};
use std::hash::Hash;
use std::time::Duration;
use {
    yinz_types::data::Event, yinz_types::data::EventType, yinz_types::data::LayoutInfo,
    yinz_types::data::LayoutWithError, yinz_types::data::ListPanesResponse,
    yinz_types::data::ListTabsResponse, yinz_types::data::PaneInfo,
    yinz_types::data::PaneListEntry, yinz_types::data::PaneManifest, yinz_types::data::SessionInfo,
    yinz_types::data::TabInfo,
};

/// The longest name in a tab's whole title. No bar has room for more, but a program can set any title.
const MAX_TITLE_NAME_WIDTH: usize = 1024;

/// What a tab shows a plugin.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct TabLabel {
    /// Cut to the width that every bar has room for.
    pub(super) name: String,
    pub(super) title: TabTitle,
}

fn names_within(names: &[String], columns: usize) -> String {
    let title = TabTitle {
        names: names.to_vec(),
        ..TabTitle::default()
    };
    title.names_within(columns, false, ellipsize)
}

/// What tells apart tabs that show the same project: " #1" and so on, in this order.
///
/// A project only one tab is on reads better without a " #1" that implies a " #2"
/// somewhere. Two or more, and every one of them is numbered — a bare name beside a
/// numbered one would look like the original and its copies.
fn ordinals<T: Eq + Hash>(projects: &[Option<T>]) -> Vec<String> {
    let mut counts: HashMap<&T, usize> = HashMap::new();
    for project in projects.iter().flatten() {
        *counts.entry(project).or_default() += 1;
    }
    let mut seen: HashMap<&T, usize> = HashMap::new();
    projects
        .iter()
        .map(|project| match project {
            Some(project) if counts[project] > 1 => {
                let ordinal = seen.entry(project).or_default();
                *ordinal += 1;
                format!(" #{ordinal}")
            },
            _ => String::new(),
        })
        .collect()
}

pub(super) struct LayoutWatcher(pub(super) tokio::task::JoinHandle<()>);

impl Drop for LayoutWatcher {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl Screen {
    // TabUpdate and PaneUpdate can have no subscribers and include hidden panes.
    // Derive the actual visible set independently of guest subscriptions.
    pub(super) fn report_status_targets(&self) -> Result<()> {
        use yinz_types::data::StatusTarget;
        if self.migration_reports_suspended() {
            return Ok(());
        }
        let targets = self
            .core
            .active_tab_ids
            .iter()
            .filter_map(|(&client, &id)| {
                let tab = self.core.tabs.get(&id)?;
                let visible = [StatusTarget::Session, StatusTarget::Tab(id)]
                    .into_iter()
                    .chain(
                        tab.kitty_visible_pane_ids()
                            .into_iter()
                            .map(StatusTarget::Pane),
                    )
                    .collect();
                let viewport = yinz_runtime::envs::StatusViewport {
                    targets: visible,
                    tab_incarnation: tab.agent_tab_incarnation().to_owned(),
                };
                Some((client, viewport))
            })
            .collect();
        let senders = &self.core.bus.senders;
        if senders.session.status_targets.replace(targets)
            && senders.session.status_targets.watched()
        {
            senders
                .send_to_plugin(PluginInstruction::StatusSegmentsChanged)
                .context("refresh status segments for visible targets")?;
        }
        Ok(())
    }

    pub fn generate_and_report_tab_state(&mut self) -> Result<Vec<TabInfo>> {
        self.report_status_targets()?;
        let mut plugin_updates = vec![];
        let mut tab_infos_for_screen_state = BTreeMap::new();
        let tab_labels = self.tab_labels();
        for tab in self.core.tabs.values() {
            let all_focused_clients: Vec<ClientId> = self
                .core
                .active_tab_ids
                .iter()
                .filter(|(_c_id, tab_position)| **tab_position == tab.id())
                .map(|(c_id, _)| c_id)
                .copied()
                .collect();
            let (active_swap_layout_name, is_swap_layout_dirty) = tab.swap_layout_info();
            let tab_viewport = tab.get_viewport();
            let tab_display_area = tab.get_display_area();
            let selectable_tiled_panes_count = tab.get_selectable_tiled_panes_count();
            let selectable_floating_panes_count = tab.get_selectable_floating_panes_count();
            let tab_info_for_screen = TabInfo {
                group: self.tab_group_info(tab.id()),
                position: tab.position(),
                name: tab_labels[&tab.id()].name.clone(),
                title: None,
                active: self.core.active_tab_ids.values().any(|i| i == &tab.id()),
                focus_history_rank: None,
                panes_to_hide: tab.panes_to_hide_count(),
                is_fullscreen_active: tab.is_fullscreen_active(),
                is_sync_panes_active: tab.is_sync_panes_active(),
                are_floating_panes_visible: tab.are_floating_panes_visible(),
                other_focused_client_slots: self.color_slots(&all_focused_clients),
                other_focused_clients: all_focused_clients,
                active_swap_layout_name,
                is_swap_layout_dirty,
                viewport_rows: yinz_types::position::RowCount::new(tab_viewport.rows),
                viewport_columns: yinz_types::position::ColumnCount::new(tab_viewport.cols),
                display_area_rows: yinz_types::position::RowCount::new(tab_display_area.rows),
                display_area_columns: yinz_types::position::ColumnCount::new(tab_display_area.cols),
                selectable_tiled_panes_count,
                selectable_floating_panes_count,
                tab_id: tab.id(),
                incarnation: Some(tab.agent_tab_incarnation().to_owned()),
                has_bell_notification: tab.has_pending_bell()
                    && !self.core.active_tab_ids.values().any(|i| i == &tab.id()),
                is_flashing_bell: tab.bell_flashing()
                    && !self.core.active_tab_ids.values().any(|i| i == &tab.id()),
            };
            tab_infos_for_screen_state.insert(tab.position(), tab_info_for_screen);
        }
        for (client_id, active_tab_index) in self.core.active_tab_ids.iter() {
            let mut plugin_tab_updates = vec![];
            let focus_ranks: HashMap<_, _> = self
                .core
                .tab_history
                .get(client_id)
                .into_iter()
                .flatten()
                .enumerate()
                .filter(|(_, id)| *id != active_tab_index)
                .map(|(rank, id)| (*id, rank))
                .collect();
            for tab in self.core.tabs.values() {
                let other_focused_clients: Vec<ClientId> = if self.core.session_is_mirrored {
                    vec![]
                } else {
                    self.core
                        .active_tab_ids
                        .iter()
                        .filter(|(c_id, tab_position)| {
                            **tab_position == tab.id() && *c_id != client_id
                        })
                        .map(|(c_id, _)| c_id)
                        .copied()
                        .collect()
                };
                let (active_swap_layout_name, is_swap_layout_dirty) = tab.swap_layout_info();
                let tab_viewport = tab.get_viewport();
                let tab_display_area = tab.get_display_area();
                let selectable_tiled_panes_count = tab.get_selectable_tiled_panes_count();
                let selectable_floating_panes_count = tab.get_selectable_floating_panes_count();
                let tab_info_for_plugins = TabInfo {
                    group: self.tab_group_info(tab.id()),
                    position: tab.position(),
                    name: tab_labels[&tab.id()].name.clone(),
                    title: Some(tab_labels[&tab.id()].title.clone()),
                    active: *active_tab_index == tab.id(),
                    focus_history_rank: focus_ranks.get(&tab.id()).copied(),
                    panes_to_hide: tab.panes_to_hide_count(),
                    is_fullscreen_active: tab.is_fullscreen_active(),
                    is_sync_panes_active: tab.is_sync_panes_active(),
                    are_floating_panes_visible: tab.are_floating_panes_visible(),
                    other_focused_client_slots: self.color_slots(&other_focused_clients),
                    other_focused_clients,
                    active_swap_layout_name,
                    is_swap_layout_dirty,
                    viewport_rows: yinz_types::position::RowCount::new(tab_viewport.rows),
                    viewport_columns: yinz_types::position::ColumnCount::new(tab_viewport.cols),
                    display_area_rows: yinz_types::position::RowCount::new(tab_display_area.rows),
                    display_area_columns: yinz_types::position::ColumnCount::new(
                        tab_display_area.cols,
                    ),
                    selectable_tiled_panes_count,
                    selectable_floating_panes_count,
                    tab_id: tab.id(),
                    incarnation: Some(tab.agent_tab_incarnation().to_owned()),
                    has_bell_notification: tab.has_pending_bell() && *active_tab_index != tab.id(),
                    is_flashing_bell: tab.bell_flashing() && *active_tab_index != tab.id(),
                };
                plugin_tab_updates.push(tab_info_for_plugins);
            }
            plugin_tab_updates.sort_by_key(|a| a.position);
            let target_plugin_ids = self.targeted_plugin_ids(*client_id, EventType::TabUpdate);
            if self.core.cli_event_subscribers_present && target_plugin_ids.is_empty() {
                plugin_updates.push((
                    Some(CLI_EVENTS_ONLY_TARGET),
                    None,
                    Event::TabUpdate(plugin_tab_updates.clone()),
                ));
            }
            for plugin_id in target_plugin_ids {
                plugin_updates.push((
                    Some(plugin_id),
                    Some(*client_id),
                    Event::TabUpdate(plugin_tab_updates.clone()),
                ));
            }
        }
        let tab_infos: Vec<_> = tab_infos_for_screen_state.into_values().collect();
        // Background services keep tracking tabs while no terminal client is attached.
        if self.core.active_tab_ids.is_empty() {
            for ((plugin_id, client_id), subscriptions) in
                &self.core.background_plugin_subscriptions
            {
                if subscriptions.contains(&EventType::TabUpdate) {
                    plugin_updates.push((
                        Some(*plugin_id),
                        Some(*client_id),
                        Event::TabUpdate(tab_infos.clone()),
                    ));
                }
            }
        }
        if !self.migration_reports_suspended() {
            self.core
                .bus
                .senders
                .send_to_plugin(PluginInstruction::Update(plugin_updates))
                .context("failed to update tabs")?;
        }
        Ok(tab_infos)
    }
    pub(super) fn local_pane_infos(&self, tab: &Tab) -> Vec<PaneInfo> {
        let mut panes = tab.pane_infos();
        // A plugin pane is not a process in a folder, so it is left without one.
        for pane_info in &mut panes {
            let PaneId::Terminal(terminal_id) = pane_info.id else {
                continue;
            };
            pane_info.process.cwd = self
                .core
                .terminal_cwds
                .get(&terminal_id)
                .map(|cwd| cwd.to_string_lossy().into_owned());
            pane_info.process.process_serial = self.core.process_serials.get(&terminal_id).copied();
            pane_info.process.host = self.core.terminal_hosts.get(&terminal_id).cloned();
        }
        panes
    }

    pub(super) fn generate_and_report_pane_state(&mut self) -> Result<PaneManifest> {
        self.report_status_targets()?;
        // A tab switch may already be publishing the new geometry before the render pass.
        if std::mem::take(&mut self.core.cutout_resize_pending) {
            self.core.pane_subscriber_snapshots_dirty = true;
        }
        self.agents.invalidate_event_snapshot();
        let mut pane_manifest = PaneManifest::default();
        for tab in self.core.tabs.values() {
            pane_manifest
                .panes
                .insert(tab.position(), self.local_pane_infos(tab));
        }
        let mut plugin_updates = vec![];
        let client_ids: Vec<ClientId> = self.core.active_tab_ids.keys().copied().collect();
        for client_id in client_ids {
            let target_plugin_ids = self.targeted_plugin_ids(client_id, EventType::PaneUpdate);
            for plugin_id in target_plugin_ids {
                plugin_updates.push((
                    Some(plugin_id),
                    Some(client_id),
                    Event::PaneUpdate(pane_manifest.clone()),
                ));
            }
        }
        if self.core.active_tab_ids.is_empty() {
            for ((plugin_id, client_id), subscriptions) in
                &self.core.background_plugin_subscriptions
            {
                if subscriptions.contains(&EventType::PaneUpdate) {
                    plugin_updates.push((
                        Some(*plugin_id),
                        Some(*client_id),
                        Event::PaneUpdate(pane_manifest.clone()),
                    ));
                }
            }
        }
        // No plugin wants the manifest but a `yinz events` client does: address it to no
        // plugin, and the plugin thread forwards it without loading anything.
        if self.core.cli_event_subscribers_present && plugin_updates.is_empty() {
            plugin_updates.push((
                Some(CLI_EVENTS_ONLY_TARGET),
                None,
                Event::PaneUpdate(pane_manifest.clone()),
            ));
        }
        if !plugin_updates.is_empty() && !self.migration_reports_suspended() {
            self.core
                .bus
                .senders
                .send_to_plugin(PluginInstruction::Update(plugin_updates))
                .context("failed to update pane state")?;
        }

        Ok(pane_manifest)
    }

    pub(super) fn collect_pane_list(&self, show_all: bool) -> Result<ListPanesResponse> {
        fn should_include_pane(pane_info: &PaneInfo, show_all: bool) -> bool {
            pane_info.focus.is_selectable || show_all
        }

        fn create_pane_list_entry(
            pane_info: PaneInfo,
            tab: &crate::tab::Tab,
            tab_name: &str,
        ) -> PaneListEntry {
            PaneListEntry {
                pane_info,
                tab_id: tab.id(),
                tab_position: tab.position(),
                tab_name: tab_name.to_owned(),
                tab_incarnation: Some(tab.agent_tab_incarnation().to_owned()),
                pane_command: None,
                pane_cwd: None,
            }
        }

        fn sort_panes_by_tab_and_type(pane_entries: &mut [PaneListEntry]) {
            pane_entries
                .sort_by_key(|e| (e.tab_position, !e.pane_info.is_plugin(), e.pane_info.id));
        }

        let mut pane_entries = Vec::new();
        let tab_names = self.plugin_tab_names();

        for tab in self.core.tabs.values() {
            for mut pane_info in tab.pane_infos() {
                if let PaneId::Terminal(id) = pane_info.id {
                    pane_info.process.process_serial = self.core.process_serials.get(&id).copied();
                }
                if should_include_pane(&pane_info, show_all) {
                    pane_entries.push(create_pane_list_entry(
                        pane_info,
                        tab,
                        &tab_names[&tab.id()],
                    ));
                }
            }
        }

        sort_panes_by_tab_and_type(&mut pane_entries);
        Ok(pane_entries)
    }

    pub(super) fn collect_tab_list(&self, _client_id: ClientId) -> Result<ListTabsResponse> {
        let mut tab_infos = Vec::new();
        let tab_names = self.plugin_tab_names();

        for tab in self.core.tabs.values() {
            if let Some(tab_info) = self.get_tab_info(tab.id(), &tab_names) {
                tab_infos.push(tab_info);
            }
        }

        // Sort by position (display order)
        tab_infos.sort_by_key(|t| t.position);

        Ok(tab_infos)
    }

    pub(super) fn get_current_tab_info(&self, client_id: ClientId) -> Result<Option<TabInfo>> {
        match self.core.active_tab_ids.get(&client_id) {
            Some(active_tab_id) => Ok(self.get_tab_info(*active_tab_id, &self.plugin_tab_names())),
            None => Ok(None),
        }
    }

    /// The name each tab shows a plugin, which is not always the name it holds.
    ///
    /// Names are chosen in this order:
    ///
    /// 1. An explicit tab name.
    /// 2. A lone pane that lends its own title (see [`Tab::lent_pane_title`]).
    /// 3. The project the tab is working on, when a plugin has told us of one.
    /// 4. The default or layout name the tab was born with.
    ///
    /// Explicit and default names are stored on the tab. The other two are worked out afresh
    /// each time, so a tab the user renames in this session keeps that name, and a
    /// tab goes back to its own the moment the thing that was lending it one is
    /// gone. A name the tab was born with does not hold the other two off: nobody
    /// chose it for this tab's work, so it is only what shows when nothing better is
    /// known. Nothing here
    /// reaches session serialization, which wants the name the user would
    /// recognise as theirs.
    ///
    /// Whichever name wins then carries the exit marker of a lone pane
    /// that has stopped ([`Tab::exit_marker`]). That is not a name and does
    /// not compete with the others: it says the pane is finished, which is worth
    /// saying about a tab called "agents" as much as about one called "vim README".
    ///
    /// A tab down to one pane leads whichever name won with that pane's id
    /// ([`Tab::lone_pane_id_marker`]). Same story as the marker: not a name, just
    /// the label the pane's own frame wears, said where the eye already is.
    ///
    /// The decorations are charged to [`Tab::tab_name_budget`] and the winning name is cut
    /// to what is left, so the finished string fits the cap the bars apply anyway
    /// ([`Tab::MAX_TAB_NAME_WIDTH`]) and they have nothing to take off the end - which is where
    /// the exit marker lives, and the part a reader could not put back.
    ///
    /// A bar with room for more than that shortens the whole title itself
    /// ([`Self::tab_labels`]).
    pub(super) fn plugin_tab_names(&self) -> HashMap<TabId, String> {
        let labels = self.tab_labels().into_iter();
        labels.map(|(id, label)| (id, label.name)).collect()
    }

    /// What each tab shows a plugin: its name, and the whole title that is cut from.
    pub(super) fn tab_labels(&self) -> HashMap<TabId, TabLabel> {
        // Positions, because the `#1`/`#2` a collision earns are read off the tab
        // bar left to right. Ids would number by age instead, which is invisible.
        let mut by_position: Vec<&Tab> = self.core.tabs.values().collect();
        by_position.sort_by_key(|tab| tab.position());

        let projects: Vec<_> = by_position
            .iter()
            .map(|tab| self.tab_project_name(tab).map(TabTitle::split_names))
            .collect();
        let shortened: Vec<_> = projects
            .iter()
            .map(|names| Some(names_within(names.as_ref()?, Tab::MAX_TAB_NAME_WIDTH)))
            .collect();
        // Projects that differ only in what the name has no room for need a number
        // there and in a shortened title, but none in the whole one. A title that needs
        // one has the name's, because dialogs and lists show the name of a tab that a bar
        // shows the title of.
        let numbers = ordinals(&shortened)
            .into_iter()
            .zip(ordinals(&projects))
            .map(|(name, title)| match title.is_empty() {
                true => (name, title),
                false => (name.clone(), name),
            });

        let mut labels = HashMap::new();
        for ((tab, project), (name_number, title_number)) in
            by_position.into_iter().zip(&projects).zip(numbers)
        {
            let names = match project {
                Some(names) => names.clone(),
                None => vec![tab
                    .lent_pane_title()
                    .unwrap_or_else(|| tab.name().to_owned())],
            };
            // The decorations go on whichever of the three won, and the name is cut
            // to what they leave. They say the pane has stopped and which pane it
            // is — as worth saying about a tab wearing a project's name as about one
            // wearing the title that pane lent it, and neither reconstructable from
            // what a bar would leave if it did the cutting itself. The "#1" is one
            // of them, not part of the name: or two tabs on a long shared project
            // would both end in an ellipsis and neither would say which is which.
            let attention = if tab.has_waiting_agent() { "🔔 " } else { "" };
            let before = format!("{attention}{}", tab.lone_pane_id_marker());
            let exit = tab.exit_marker();
            let budget = tab
                .tab_name_budget()
                .saturating_sub(name_number.width())
                .saturating_sub(attention.width());
            let name = names_within(&names, budget);
            let names = names
                .iter()
                .map(|name| ellipsize(name, MAX_TITLE_NAME_WIDTH))
                .collect();
            let label = TabLabel {
                name: format!("{before}{name}{name_number}{exit}"),
                title: TabTitle {
                    before,
                    names,
                    after: format!("{title_number}{exit}"),
                    after_short: format!("{name_number}{exit}"),
                },
            };
            labels.insert(tab.id(), label);
        }
        labels
    }

    /// The project name a tab shows, before any `#1`/`#2` is worked out.
    ///
    /// An explicit tab name or a lone pane's explicit title takes priority.
    fn tab_project_name(&self, tab: &Tab) -> Option<&str> {
        if !tab.tab_name_is_automatic() || tab.lent_pane_title().is_some() {
            return None;
        }
        self.core.tab_projects.get(&tab.id()).map(String::as_str)
    }

    pub(super) fn update_plugin_tab_names(&mut self) -> bool {
        let current = self.tab_labels();
        if current != self.core.last_tab_labels {
            self.core.last_tab_labels = current;
            true
        } else {
            false
        }
    }
    /// The pane half of `log_and_report_session_state`, without rebuilding tab state.
    ///
    /// Used when a pane change leaves the derived tab names unchanged.
    /// It also updates `SessionInfo`, which embeds the same
    /// pane manifest and is read by the session list and `SessionUpdate`
    /// subscribers.
    pub(super) fn report_pane_state(&mut self) -> Result<()> {
        self.update_active_pane_ids();
        let pane_manifest = self.generate_and_report_pane_state()?;
        let mut session_info = self
            .core
            .peer_sessions_cache
            .get(&self.core.session_name)
            .cloned()
            .context("current session missing from peer sessions cache")?;
        session_info.panes = pane_manifest;
        self.report_session_info(session_info)
    }

    pub(super) fn log_and_report_session_state(&mut self) -> Result<()> {
        let sockets = self
            .core
            .bus
            .senders
            .context()?
            .paths
            .socket_dir()
            .to_path_buf();
        #[cfg(test)]
        if let Some(observe) = self.core.publication_observer.as_mut() {
            observe("report");
        }
        self.sync_tab_bar_rows()?;
        self.sync_nested_guest_fullscreen_state();
        self.update_active_pane_ids();
        // generate own session info
        let pane_manifest = self.generate_and_report_pane_state()?;
        let tab_infos = self.generate_and_report_tab_state()?;
        // Lazy-load layouts on first call if cache is empty
        // After that, cache is updated by watcher via UpdateAvailableLayouts instruction
        if self.core.cached_layouts.is_empty() {
            #[cfg(not(test))]
            {
                let (layouts, errors) = yinz_config::layout::list_available_layouts(
                    self.core.layout_dir.clone(),
                    &self.core.default_layout_name,
                );
                self.core.cached_layouts = layouts;
                self.core.cached_layout_errors = errors;
            }
            #[cfg(test)]
            {
                self.core.cached_layouts = vec![];
                self.core.cached_layout_errors = vec![];
            }
        }
        let available_layouts = self.core.cached_layouts.clone();
        let creation_time = {
            let sock_path = sockets.join(&self.core.session_name);
            std::fs::metadata(&sock_path)
                .ok()
                .and_then(|f| f.created().ok().or_else(|| f.modified().ok()))
                .and_then(|d| d.elapsed().ok())
                .map(|d| Duration::from_secs(d.as_secs()))
                .unwrap_or_default()
        };
        let session_info = SessionInfo {
            name: self.core.session_name.clone(),
            web_peer_instance: None,
            agent_finished_at_us: Default::default(),
            host_id: None,
            tabs: tab_infos,
            panes: pane_manifest,
            connected_clients: self.core.active_tab_ids.keys().len(),
            is_current_session: true,
            available_layouts,
            plugins: Default::default(), // these are filled in by the wasm thread
            tab_history: self
                .core
                .tab_history
                .iter()
                .map(|(id, history)| (*id, history.clone()))
                .collect(),
            pane_history: self
                .core
                .pane_history
                .iter()
                .map(|(k, v)| (*k, v.clone()))
                .collect(),
            creation_time,
        };
        self.report_session_info(session_info)
    }

    fn report_session_info(&mut self, mut session_info: SessionInfo) -> Result<()> {
        if self.migration_reports_suspended() {
            return Ok(());
        }
        session_info.agent_finished_at_us = self.agent_finish_times(&session_info.panes);
        session_info.web_peer_instance = Some(self.core.instance_id.to_string());
        session_info.host_id = Some(self.core.bus.senders.context()?.host_id.clone());
        let err_context = || "Failed to report session info".to_string();

        self.core
            .bus
            .senders
            .send_to_background_jobs(BackgroundJob::ReportSessionInfo(
                self.core.session_name.to_owned(),
                session_info.clone(),
            ))
            .with_context(err_context)?;

        self.core
            .peer_sessions_cache
            .insert(self.core.session_name.clone(), session_info);
        self.track_finished_agents(false);
        let mut live_sessions: Vec<SessionInfo> =
            self.core.peer_sessions_cache.values().cloned().collect();
        for info in live_sessions.iter_mut() {
            info.is_current_session = info.name == self.core.session_name;
        }
        let resurrectable_sessions: Vec<(SessionName, Duration)> = self
            .core
            .resurrectable_sessions_cache
            .iter()
            .map(|(n, d)| (n.clone(), *d))
            .collect();
        self.core
            .bus
            .senders
            .send_to_plugin(PluginInstruction::Update(vec![(
                None,
                None,
                Event::SessionUpdate(live_sessions, resurrectable_sessions),
            )]))
            .with_context(err_context)?;

        Ok(())
    }
    pub(super) fn dump_layout_to_hd(&mut self) -> Result<()> {
        let err_context = || "Failed to log and report session state".to_string();
        let session_layout_metadata =
            self.session_save_layout_metadata(Some(self.core.default_shell.clone()));
        self.core
            .bus
            .senders
            .send_to_plugin(PluginInstruction::LogLayoutToHd(session_layout_metadata))
            .with_context(err_context)?;

        Ok(())
    }
    pub fn update_session_infos(
        &mut self,
        mut new_session_infos: BTreeMap<SessionName, SessionInfo>,
        resurrectable_sessions: BTreeMap<SessionName, Duration>,
    ) -> Result<()> {
        // Disk scans can lag a screen update, or omit this session before its first save.
        if let Some(current) = self.core.peer_sessions_cache.get(&self.core.session_name) {
            let mut current = current.clone();
            if let Some(scanned) = new_session_infos.get(&self.core.session_name) {
                current.creation_time = scanned.creation_time;
            }
            new_session_infos.insert(self.core.session_name.clone(), current);
        }
        self.core.peer_sessions_cache = new_session_infos;
        self.palette.peer_scan += 1;
        self.track_finished_agents(true);
        self.core.resurrectable_sessions_cache = resurrectable_sessions;
        self.core
            .bus
            .senders
            .send_to_plugin(PluginInstruction::Update(vec![(
                None,
                None,
                Event::SessionUpdate(
                    self.core.peer_sessions_cache.values().cloned().collect(),
                    self.core
                        .resurrectable_sessions_cache
                        .iter()
                        .map(|(n, c)| (n.clone(), *c))
                        .collect(),
                ),
            )]))
            .context("failed to update session info")?;
        if !self.palette.command_palettes.is_empty() {
            self.render()
                .context("failed to refresh palette sessions")?;
        }
        Ok(())
    }

    pub(super) fn restart_layout_watcher(&mut self) {
        // Aborting cannot retract results already queued on the screen bus.
        self.core.layout_watcher_generation += 1;
        self.core.layout_watcher = None;
        let (layouts, errors) = yinz_config::layout::list_available_layouts(
            self.core.layout_dir.clone(),
            &self.core.default_layout_name,
        );
        self.update_available_layouts(self.core.layout_watcher_generation, layouts, errors);
        if self.core.config_file_path.is_none() {
            return;
        }
        let Some(layout_dir) = self.core.layout_dir.clone().or_else(|| {
            self.core
                .bus
                .senders
                .context()
                .ok()?
                .paths
                .config()
                .default_layout_dir()
        }) else {
            return;
        };
        let Some(to_screen) = self.core.bus.senders.to_screen.clone() else {
            return;
        };
        let generation = self.core.layout_watcher_generation;
        let default_layout_name = self.core.default_layout_name.clone();
        self.core.layout_watcher = Some(LayoutWatcher(
            crate::global_async_runtime::get_tokio_runtime().spawn(
                yinz_config::config::watch_layout_dir_changes(
                    layout_dir,
                    default_layout_name,
                    move |layouts, errors| {
                        let to_screen = to_screen.clone();
                        async move {
                            to_screen
                                .send(ScreenInstruction::UpdateAvailableLayouts {
                                    generation,
                                    layouts,
                                    errors,
                                })
                                .context("reporting changed layouts to the screen")
                                .non_fatal();
                        }
                    },
                ),
            ),
        ));
    }

    pub fn update_available_layouts(
        &mut self,
        generation: u64,
        layouts: Vec<LayoutInfo>,
        errors: Vec<LayoutWithError>,
    ) {
        if generation != self.core.layout_watcher_generation {
            return;
        }
        self.core
            .bus
            .senders
            .send_to_plugin(PluginInstruction::LayoutListUpdate(
                layouts.clone(),
                errors.clone(),
            ))
            .context("reporting changed layouts to plugins")
            .non_fatal();
        self.core.cached_layouts = layouts;
        self.core.cached_layout_errors = errors;
    }
}
