//! Applying, validating, and cycling pane layouts.

use super::swap_layouts::{SwapLayouts, TiledLayoutSelection};
use super::{StackList, StackListId, Tab};
use crate::panes::{is_ui_pane, NewPaneFocus, PaneId, PaneUpdate};
use crate::plugins::PluginId;
use crate::pty_writer::PtyWriteInstruction;
use crate::route::NotificationEnd;
use crate::ClientId;
use std::collections::{HashMap, HashSet};
use yinz_panes::layout_applier::{
    LayoutApplier, LayoutPane, PreparedTiledLayout, WorkerLayoutSlot,
};
use yinz_panes::pane::{HoldForCommand, MIN_TERMINAL_HEIGHT, MIN_TERMINAL_WIDTH};
use yinz_panes::panes::stack_member_geoms;

use yinz_runtime::errors::prelude::*;
use yinz_types::data::PaneTree;
use yinz_types::input::layout::FloatingPaneLayout;
use yinz_types::input::layout::RunPluginOrAlias;
use yinz_types::input::layout::SwapFloatingLayout;
use yinz_types::input::layout::SwapTiledLayout;
use yinz_types::input::layout::TiledPaneLayout;
use yinz_types::internal_ids::TerminalId;
use yinz_types::pane_size::{Dimension, PaneGeom, Viewport};

pub(super) struct PreparedTiledSwap {
    selection: TiledLayoutSelection,
    layout: PreparedTiledLayout,
    ordinary_lists: Vec<StackListId>,
}

/// One axis of a region being divided, in cells from the viewport's edge. The edges stay exact
/// until they become cells, so regions that meet at an edge agree on its cell.
#[derive(Clone, Copy)]
struct Extent {
    start: f64,
    len: f64,
    /// Share of the viewport's whole axis, which is what the layout solver works with.
    percent: f64,
}

impl Extent {
    fn whole(cells: usize) -> Self {
        Self {
            start: 0.0,
            len: cells as f64,
            percent: 100.0,
        }
    }

    /// The part between the cumulative weights `before` and `before + weight` of `total`.
    fn part(self, before: u64, weight: u32, total: u64) -> Self {
        let share = |weight: f64| weight / total as f64;
        Self {
            start: self.start + self.len * share(before as f64),
            len: self.len * share(f64::from(weight)),
            percent: self.percent * share(f64::from(weight)),
        }
    }

    fn cells(self) -> (usize, Dimension) {
        // Hundredths first, so that the same edge reached by two divisions rounds the same way.
        let cell = |edge: f64| ((edge * 100.0).round() / 100.0).round() as usize;
        let start = cell(self.start);
        let mut dimension = Dimension::percent(self.percent);
        dimension.set_inner(cell(self.start + self.len).saturating_sub(start));
        (start, dimension)
    }
}

/// One leaf of a tree: the panes it holds, top to bottom, and their common rectangle.
struct Region<'a> {
    members: &'a [PaneId],
    geom: PaneGeom,
}

impl Region<'_> {
    /// The member that stands for the region while it is solved.
    fn representative(&self) -> PaneId {
        self.members[0]
    }

    /// Refuse `geom` for this region unless its open member has the minimum size beside a title
    /// row for each other member.
    fn check_minimum_size(&self, geom: &PaneGeom) -> Result<()> {
        let (cols, rows) = (geom.cols.as_usize(), geom.rows.as_usize());
        let id = self.representative();
        let others = self.members.len() - 1;
        let min_rows = MIN_TERMINAL_HEIGHT + others;
        if cols < MIN_TERMINAL_WIDTH || rows < min_rows {
            let what = if others == 0 {
                format!("pane {id}")
            } else {
                format!("the stack of {} panes from {id}", self.members.len())
            };
            bail!(
                "{what} would be {cols} columns by {rows} rows; the minimum is \
                 {MIN_TERMINAL_WIDTH} by {min_rows}"
            );
        }
        Ok(())
    }
}

/// The region of every leaf of `tree`, in tree order, dividing a `cols` by `rows` area.
fn divide<'a>(tree: &'a PaneTree, cols: Extent, rows: Extent, regions: &mut Vec<Region<'a>>) {
    let mut leaf = |members| {
        let (x, cols) = cols.cells();
        let (y, rows) = rows.cells();
        let geom = PaneGeom {
            x,
            y,
            rows,
            cols,
            ..Default::default()
        };
        regions.push(Region { members, geom });
    };
    let (children, side_by_side) = match tree {
        PaneTree::Pane(id) => return leaf(std::slice::from_ref(id)),
        PaneTree::Stack(members) => return leaf(members),
        PaneTree::Row(children) => (children, true),
        PaneTree::Column(children) => (children, false),
    };
    let total = children.iter().map(|(weight, _)| u64::from(*weight)).sum();
    let mut before = 0;
    for (weight, child) in children {
        if side_by_side {
            divide(child, cols.part(before, *weight, total), rows, regions);
        } else {
            divide(child, cols, rows.part(before, *weight, total), regions);
        }
        before += u64::from(*weight);
    }
}

fn ranges_overlap((a, a_len): (usize, usize), (b, b_len): (usize, usize)) -> bool {
    a < b + b_len && b < a + a_len
}

fn overlaps(a: &Viewport, b: &Viewport) -> (bool, bool) {
    (
        ranges_overlap((a.x, a.cols), (b.x, b.cols)),
        ranges_overlap((a.y, a.rows), (b.y, b.rows)),
    )
}

/// Whether `areas` cover `viewport` completely, without overlap and without reaching outside it.
fn covers_exactly(viewport: &Viewport, areas: &[Viewport]) -> bool {
    let inside = areas.iter().all(|area| {
        area.x >= viewport.x
            && area.y >= viewport.y
            && area.x + area.cols <= viewport.x + viewport.cols
            && area.y + area.rows <= viewport.y + viewport.rows
    });
    let disjoint = areas.iter().enumerate().all(|(index, area)| {
        areas[index + 1..]
            .iter()
            .all(|other| overlaps(area, other) != (true, true))
    });
    let covered: usize = areas.iter().map(|area| area.cols * area.rows).sum();
    inside && disjoint && covered == viewport.cols * viewport.rows
}

impl Tab {
    /// Rearrange the tiled panes into `tree`, leaving the UI bars alone. Every client keeps its
    /// focus, also one that is away from the tab, except that clients on different members of one
    /// stack end up sharing one.
    ///
    /// The whole arrangement is checked and solved on detached panes first, so an error leaves
    /// the tab as it was.
    pub fn arrange_panes(&mut self, tree: &PaneTree) -> Result<()> {
        tree.check_shape().map_err(|error| anyhow!(error))?;
        self.check_can_arrange(&tree.pane_ids())?;
        let geoms = self.arranged_geoms(tree)?;

        self.agent_tab.cleanup_allowed = false;
        self.agent_tab.reserved_layout_slot = false;
        self.tiled_panes.clear_tombstones();
        let lists = self.tiled_stack_lists().map(|(id, _)| id).collect();
        self.return_hidden_members_to_grid(lists);
        for (id, geom) in geoms {
            self.tiled_panes.set_geom_for_pane_with_id(&id, geom);
        }
        // Opens the member of each stack that a client in the tab is focused on.
        self.tiled_panes.reapply_pane_focus();
        self.swap_layouts.set_is_tiled_damaged();
        let finished = self.finish_tiled_relayout();
        // The panes have moved even if a send failed. Only now are the stack lists formed again.
        self.move_away_clients_to_visible_members();
        self.revalidate_worker_stacks();
        finished
    }

    /// A client cannot return to a hidden member of a stack list: it would land on an unrelated
    /// pane. Those in the tab are on visible members already.
    fn move_away_clients_to_visible_members(&mut self) {
        let hidden: Vec<(PaneId, PaneId)> = self
            .tiled_stack_lists()
            .flat_map(|(_, list)| list.members.iter().map(|member| (*member, list.visible)))
            .filter(|(member, visible)| member != visible)
            .collect();
        for (member, visible) in hidden {
            self.tiled_panes.retarget_away_clients(member, visible);
            if self.departed_focus.tiled == Some(member) {
                self.departed_focus.tiled = Some(visible);
            }
        }
    }

    /// Refuse a tab whose tiled region cannot be divided freely, and a set of panes other than
    /// the tab's tiled panes without its UI bars.
    fn check_can_arrange(&self, named: &[PaneId]) -> Result<()> {
        if self.is_pending {
            bail!("the tab's layout is still pending");
        }
        if self.is_fullscreen_active() {
            bail!("the tab has a fullscreen pane");
        }
        // `suppressed_panes` also holds panes that are no list members, so go by the lists.
        let hidden_members = self.tiled_stack_lists().flat_map(|(_, list)| {
            list.members
                .iter()
                .filter_map(|id| Some((id, &self.suppressed_panes.get(id)?.pane)))
        });
        let (bars, content): (Vec<_>, Vec<_>) = self
            .tiled_panes
            .get_panes()
            .chain(hidden_members)
            .partition(|(_, pane)| is_ui_pane(pane.as_ref()));
        if let Some((id, _)) = bars.iter().find(|(id, pane)| {
            pane.position_and_size().is_stacked() || self.pane_is_stack_list_member(id)
        }) {
            bail!("UI pane {id} is in a stack, so it has no place of its own to keep");
        }
        let bar_ids: HashSet<PaneId> = bars.iter().map(|(id, _)| **id).collect();
        let content_ids: HashSet<PaneId> = content.iter().map(|(id, _)| **id).collect();
        let named_ids: HashSet<PaneId> = named.iter().copied().collect();
        let list = |mut ids: Vec<PaneId>| {
            ids.sort_unstable();
            let ids: Vec<_> = ids.iter().map(ToString::to_string).collect();
            ids.join(", ")
        };
        let named_bars: Vec<_> = named_ids.intersection(&bar_ids).copied().collect();
        let missing: Vec<_> = content_ids.difference(&named_ids).copied().collect();
        let unexpected: Vec<_> = named_ids
            .difference(&content_ids)
            .filter(|id| !bar_ids.contains(id))
            .copied()
            .collect();
        let problems: Vec<_> = [
            ("missing", missing),
            ("unexpected, not tiled", unexpected),
            ("UI bars, which keep their place", named_bars),
        ]
        .into_iter()
        .filter(|(_, ids)| !ids.is_empty())
        .map(|(problem, ids)| format!("{problem}: {}", list(ids)))
        .collect();
        if !problems.is_empty() {
            bail!(
                "the tree must name every tiled pane of the tab and no other; {}",
                problems.join("; ")
            );
        }

        let viewport = self.viewport.get();
        for (id, pane) in bars {
            let geom = pane.position_and_size();
            let fixed_on_its_axis = match overlaps(&geom.into(), &viewport) {
                (true, true) => bail!("UI pane {id} lies inside the area of the tiled panes"),
                (true, false) => geom.rows.is_fixed(),
                (false, true) => geom.cols.is_fixed(),
                // It shares neither rows nor columns with the panes.
                (false, false) => true,
            };
            if !fixed_on_its_axis {
                bail!("UI bar {id} takes a percentage of the tab instead of a fixed size");
            }
        }
        Ok(())
    }

    /// The geometry to give each pane of `tree`, checked against what the layout solver makes of
    /// it. The solver sees one plain rectangle per leaf; stacks are filled in afterwards.
    fn arranged_geoms(&mut self, tree: &PaneTree) -> Result<Vec<(PaneId, PaneGeom)>> {
        let viewport = self.viewport.get();
        let mut regions = Vec::new();
        divide(
            tree,
            Extent::whole(viewport.cols),
            Extent::whole(viewport.rows),
            &mut regions,
        );
        for region in &mut regions {
            region.geom.x += viewport.x;
            region.geom.y += viewport.y;
            region.check_minimum_size(&region.geom)?;
        }

        let solved = self
            .layout_applier(None)
            .solve_regions(
                regions
                    .iter()
                    .map(|region| (region.representative(), region.geom)),
            )
            .context("the arrangement does not fit the tab")?;
        let mut areas = Vec::with_capacity(regions.len());
        for region in &regions {
            let id = region.representative();
            let geom = solved
                .get(&id)
                .with_context(|| format!("the solver lost pane {id}"))?;
            region.check_minimum_size(geom)?;
            areas.push(Viewport::from(*geom));
        }
        if !covers_exactly(&viewport, &areas) {
            bail!("the arrangement does not fill the tab without gaps or overlap");
        }

        let mut geoms = Vec::new();
        // No bar is stacked, so the IDs of the new stacks can count from 0.
        for (stack_id, region) in regions.iter().enumerate() {
            if let [id] = region.members {
                geoms.push((*id, region.geom));
                continue;
            }
            let open = self.member_to_open(region.members);
            let members = stack_member_geoms(region.geom, stack_id, region.members.len(), open);
            geoms.extend(region.members.iter().copied().zip(members));
        }
        // A layout numbers all its slots, bars included. Skipping the bars' numbers gives the
        // panes those of the content slots, which keeps them in tree order in the next swap.
        let bar_positions: HashSet<usize> = self
            .tiled_panes
            .get_panes()
            .filter(|(_, pane)| is_ui_pane(pane.as_ref()))
            .filter_map(|(_, pane)| pane.position_and_size().logical_position)
            .collect();
        let slots = (0..).filter(|slot| !bar_positions.contains(slot));
        for ((_, geom), slot) in geoms.iter_mut().zip(slots) {
            geom.logical_position = Some(slot);
        }
        Ok(geoms)
    }

    /// The index of the member to open in a new stack of `members`, before the focus of the clients
    /// in the tab is applied. Of the members that show their content, one that a client will return
    /// to goes before the first listed.
    fn member_to_open(&self, members: &[PaneId]) -> usize {
        // Someone who joins an empty tab takes the place of the last to leave it.
        let departed = self
            .departed_focus
            .tiled
            .filter(|_| self.connected_clients.is_empty());
        members
            .iter()
            .enumerate()
            .filter(|(_, id)| self.shows_content_in_grid(**id))
            .min_by_key(|(_, id)| {
                (
                    departed != Some(**id),
                    !self.tiled_panes.pane_id_is_focused(id),
                )
            })
            .map_or(0, |(index, _)| index)
    }

    /// Whether a tiled pane shows more than the title row of a collapsed stack member.
    fn shows_content_in_grid(&self, id: PaneId) -> bool {
        self.tiled_panes
            .get_pane(id)
            .is_some_and(|pane| !pane.position_and_size().is_collapsed_in_stack())
    }

    pub(super) fn layout_applier(
        &mut self,
        blocking_terminal: Option<(TerminalId, NotificationEnd)>,
    ) -> LayoutApplier<'_> {
        self.layout_parts(blocking_terminal).0
    }

    fn layout_parts(
        &mut self,
        blocking_terminal: Option<(TerminalId, NotificationEnd)>,
    ) -> (LayoutApplier<'_>, &SwapLayouts) {
        let environment = self.pane_environment();
        (
            LayoutApplier::new(
                &self.viewport,
                &self.senders,
                &self.connected_clients_in_app,
                &self.style,
                &self.display_area,
                &mut self.tiled_panes,
                &mut self.floating_panes,
                self.pane_frame_style,
                &mut self.focus_pane_id,
                self.terminal_io.clone(),
                &environment,
                blocking_terminal,
            ),
            &self.swap_layouts,
        )
    }

    pub fn validate_layout(
        &mut self,
        layout: &TiledPaneLayout,
        floating_panes_layout: &[FloatingPaneLayout],
        new_terminal_ids: &[(TerminalId, HoldForCommand)],
        new_floating_terminal_ids: &[(TerminalId, HoldForCommand)],
        new_plugin_ids: &HashMap<RunPluginOrAlias, Vec<PluginId>>,
    ) -> Result<()> {
        self.layout_applier(None)
            .validate_layout(
                layout,
                floating_panes_layout,
                new_terminal_ids,
                new_floating_terminal_ids,
                new_plugin_ids,
            )
            .context("invalid tab layout")
    }

    pub fn validate_override_layout(
        &mut self,
        layout: &TiledPaneLayout,
        floating_panes_layout: &[FloatingPaneLayout],
        new_terminal_ids: &[(TerminalId, HoldForCommand)],
        new_floating_terminal_ids: &[(TerminalId, HoldForCommand)],
        new_plugin_ids: &HashMap<RunPluginOrAlias, Vec<PluginId>>,
        retain_existing_terminal_panes: bool,
        retain_existing_plugin_panes: bool,
        client_id: ClientId,
    ) -> Result<usize> {
        let metadata = self
            .layout_applier(None)
            .validate_override_layout(
                layout,
                floating_panes_layout,
                new_terminal_ids,
                new_floating_terminal_ids,
                new_plugin_ids,
                retain_existing_terminal_panes,
                retain_existing_plugin_panes,
                client_id,
            )
            .context("invalid replacement tab layout")?;
        Ok(metadata.new_pane_bytes
            + self
                .retained_metadata_bytes_except(&metadata.closed_panes)
                .map_err(|e| anyhow!(e))?)
    }

    pub fn apply_layout(
        &mut self,
        mut layout: TiledPaneLayout,
        floating_panes_layout: Vec<FloatingPaneLayout>,
        new_terminal_ids: Vec<(TerminalId, HoldForCommand)>,
        new_floating_terminal_ids: Vec<(TerminalId, HoldForCommand)>,
        new_plugin_ids: HashMap<RunPluginOrAlias, Vec<PluginId>>,
        client_id: ClientId,
        mut blocking_terminal: Option<(TerminalId, NotificationEnd)>,
    ) -> Result<()> {
        // Panes record the default shell as no run at all, except a held one, which keeps its
        // command. Name the panes to ignore the way they do, or one that already arrived looks
        // absent.
        for run in &mut layout.run_instructions_to_ignore {
            if !self.tiled_panes.has_pane_with_run(run) {
                *run = self.normalize_invoked_with_for_default_shell(run.take());
            }
        }
        // The pane a tab was opened for, launched or warped, can arrive after the layout: hold
        // the slot of an absent pane for it. The marker is consumed whatever happens below.
        let reserve_slot = std::mem::take(&mut self.agent_tab.layout_slot_expected)
            && layout
                .run_instructions_to_ignore
                .iter()
                .any(|run| !self.tiled_panes.has_pane_with_run(run));
        if !new_terminal_ids.is_empty()
            || !new_floating_terminal_ids.is_empty()
            || new_plugin_ids.values().any(|ids| !ids.is_empty())
        {
            self.agent_tab.cleanup_allowed = false;
        }
        if let Err(error) = self.validate_layout(
            &layout,
            &floating_panes_layout,
            &new_terminal_ids,
            &new_floating_terminal_ids,
            &new_plugin_ids,
        ) {
            if let Some((_, completion)) = blocking_terminal.as_mut() {
                completion.set_error_message(format!("{error:#}"));
                completion.set_exit_status(1);
            }
            return Err(error);
        }
        let should_show_floating_panes = self
            .layout_applier(blocking_terminal)
            .apply_layout(
                layout.clone(),
                floating_panes_layout.clone(),
                new_terminal_ids,
                new_floating_terminal_ids,
                new_plugin_ids,
                client_id,
            )
            .context("failed to apply tab layout")?;
        self.agent_tab.reserved_layout_slot = reserve_slot;
        self.swap_layouts
            .set_base_layout((layout, floating_panes_layout));
        if should_show_floating_panes != self.floating_panes.panes_are_visible() {
            self.toggle_floating_panes(Some(client_id), None, None)
                .non_fatal();
        }
        self.tiled_panes.reapply_pane_frames();
        self.is_pending = false;
        // The first frame would otherwise lay the tab out again for its viewers' cutouts, after
        // the buffered instructions and the processes in its panes have seen the first layout.
        self.sync_cutout_rows()
            .context("fit a new layout's tab bar to its viewers' cutouts")?;
        self.apply_buffered_instructions().non_fatal();
        self.complete_pending_agent_placements();
        self.refresh_overlay_expansion();
        // Panes the layout just created learn what the host supports. As before, this
        // re-application reaches only the managers' panes, not suppressed ones.
        if let Some(supported) = self.kitty_host_support {
            self.apply_to_managers(PaneUpdate::KittyHostSupport(supported));
        }
        if let Some(supported) = self.sixel_host_support {
            self.apply_to_managers(PaneUpdate::SixelHostSupport(supported));
        }
        Ok(())
    }
    pub fn override_layout(
        &mut self,
        layout: TiledPaneLayout,
        floating_panes_layout: Vec<FloatingPaneLayout>,
        new_swap_tiled_layouts: Option<Vec<SwapTiledLayout>>,
        new_swap_floating_layouts: Option<Vec<SwapFloatingLayout>>,
        new_terminal_ids: Vec<(TerminalId, HoldForCommand)>,
        new_floating_terminal_ids: Vec<(TerminalId, HoldForCommand)>,
        new_plugin_ids: HashMap<RunPluginOrAlias, Vec<PluginId>>,
        retain_existing_terminal_panes: bool,
        retain_existing_plugin_panes: bool,
        client_id: ClientId,
        mut blocking_terminal: Option<(TerminalId, NotificationEnd)>,
    ) -> Result<()> {
        self.agent_tab.cleanup_allowed = false;
        // The replacement layout decides where every pane goes.
        self.agent_tab.reserved_layout_slot = false;
        if let Err(error) = self.validate_override_layout(
            &layout,
            &floating_panes_layout,
            &new_terminal_ids,
            &new_floating_terminal_ids,
            &new_plugin_ids,
            retain_existing_terminal_panes,
            retain_existing_plugin_panes,
            client_id,
        ) {
            if let Some((_, completion)) = blocking_terminal.as_mut() {
                completion.set_error_message(format!("{error:#}"));
                completion.set_exit_status(1);
            }
            return Err(error);
        }
        let displayed_before: Vec<PaneId> = self
            .tiled_panes
            .pane_ids()
            .chain(self.floating_panes.pane_ids())
            .copied()
            .collect();
        let overridden = self
            .layout_applier(blocking_terminal)
            .override_layout(
                layout.clone(),
                floating_panes_layout.clone(),
                new_terminal_ids,
                new_floating_terminal_ids,
                new_plugin_ids,
                retain_existing_terminal_panes,
                retain_existing_plugin_panes,
                client_id,
            )
            .context("failed to override tab layout");
        // The applier ends the processes of the panes that it drops, and leaves the rest to us.
        for id in displayed_before {
            if self.has_pane_with_pid(&id) {
                continue;
            }
            let pane_tab_children = self.release_panes_hidden_with(id);
            self.announce_pane_closed(id);
            self.forget_departed_pane(id);
            for child in pane_tab_children {
                let retained = match child {
                    PaneId::Terminal(_) => retain_existing_terminal_panes,
                    PaneId::Plugin(_) => retain_existing_plugin_panes,
                };
                if !retained {
                    self.close_pane_explicitly(child, None);
                }
            }
        }
        let should_show_floating_panes = overridden?;
        // The applier removes tiled/floating pane objects directly. Release the
        // dormant descriptors of a mounted strip once its last live pane is gone.
        if !self.pane_tabs.is_empty() {
            let survivors: HashSet<_> = self.get_all_pane_ids().into_iter().collect();
            self.pane_tabs
                .retain(|_, tabs| tabs.has_surviving_member(|id| survivors.contains(&id)));
        }
        self.swap_layouts
            .set_swap_tiled_layouts(new_swap_tiled_layouts.unwrap_or_default());
        self.swap_layouts
            .set_swap_floating_layouts(new_swap_floating_layouts.unwrap_or_default());
        self.swap_layouts
            .set_base_layout((layout, floating_panes_layout));
        if should_show_floating_panes != self.floating_panes.panes_are_visible() {
            self.toggle_floating_panes(Some(client_id), None, None)
                .non_fatal();
        }

        // Retained panes absent from the replacement layout still need to fit its swap layout.
        self.swap_layouts.set_is_tiled_damaged();
        self.swap_layouts.set_is_floating_damaged();
        self.relayout_tiled_panes(false).non_fatal();
        self.relayout_floating_panes(false).non_fatal();
        self.tiled_panes.reapply_pane_frames();
        self.is_pending = false;
        LayoutApplier::offset_viewport(
            self.viewport.clone(),
            self.display_area.clone(),
            &mut self.tiled_panes,
            self.pane_frame_style,
        );
        self.sync_tab_bar_height()?;
        self.refresh_overlay_expansion();
        self.apply_buffered_instructions().non_fatal();
        self.complete_pending_agent_placements();
        Ok(())
    }
    pub fn swap_layout_info(&self) -> (Option<String>, bool) {
        if self.floating_panes.panes_are_visible() {
            self.swap_layouts.floating_layout_info()
        } else {
            self.swap_layouts.tiled_layout_info()
        }
    }
    pub(super) fn relayout_floating_panes(&mut self, search_backwards: bool) -> Result<()> {
        self.relayout_floating_panes_with_focus(search_backwards, false)
    }

    /// `preserve_focus` keeps the focused pane, whatever focus hint the layout has.
    pub(super) fn relayout_floating_panes_with_focus(
        &mut self,
        search_backwards: bool,
        preserve_focus: bool,
    ) -> Result<()> {
        if let Some(mut layout_candidate) = self
            .swap_layouts
            .swap_floating_panes(&self.floating_panes, search_backwards)
        {
            if preserve_focus {
                for pane in &mut layout_candidate {
                    pane.focus = None;
                }
            }
            self.layout_applier(None)
                .apply_floating_panes_layout_to_existing_panes(&layout_candidate)
                .non_fatal();
        }
        self.set_force_render();
        self.senders
            .send_to_pty_writer(PtyWriteInstruction::StartCachingResizes)
            .context("keep pane resizes batched until the screen event ends")?;
        Ok(())
    }
    pub fn stack_list_snapshot(&self) -> Vec<StackList> {
        self.stack_lists.values().cloned().collect()
    }

    /// Intermediate extraction must not trigger automatic layouts that dissolve lists.
    pub fn prepare_pane_extraction(&mut self) {
        self.tiled_panes.unset_fullscreen();
        self.swap_layouts.set_is_tiled_damaged();
        self.swap_layouts.set_is_floating_damaged();
    }

    /// Places the first content pane to arrive in the slot the initial layout held for it.
    ///
    /// The pane is inserted over the viewport and the base layout re-applied, so it takes the
    /// layout's content slot whatever resizes and swap relayouts did to the tab while it was
    /// waiting. Should re-application fail, the pane stays where it was inserted: it is never
    /// dropped.
    pub(super) fn fill_reserved_layout_slot(
        &mut self,
        mut pane: Box<dyn yinz_panes::pane::Pane>,
        pane_id: PaneId,
        client_id: Option<ClientId>,
    ) -> Result<()> {
        self.agent_tab.reserved_layout_slot = false;
        let viewport = self.viewport.get();
        let mut geom = yinz_types::pane_size::PaneGeom::from(&yinz_types::pane_size::Size {
            rows: viewport.rows,
            cols: viewport.cols,
        });
        geom.x = viewport.x;
        geom.y = viewport.y;
        pane.set_geom(geom);
        pane.set_active_at(std::time::Instant::now());
        self.tiled_panes.add_pane_with_existing_geom(pane_id, pane);
        let applied = self
            .swap_layouts
            .base_tiled_layout()
            .context("the tab has no base layout")
            .and_then(|layout| {
                self.layout_applier(None)
                    .apply_tiled_panes_layout_to_existing_panes(&layout)
            })
            .with_context(|| format!("failed to place pane {pane_id:?} in its layout slot"));
        match applied {
            Ok(()) => self
                .swap_layouts
                .select_base_tiled_layout(self.tiled_panes.visible_panes_count()),
            Err(error) => {
                self.swap_layouts.set_is_tiled_damaged();
                Err::<(), _>(error).non_fatal();
            },
        }
        self.tiled_panes.reapply_pane_frames();
        let display_area = self.display_area.get();
        // as in `relayout_tiled_panes`, so that the layout passes through the constraint system
        self.tiled_panes.resize(display_area).non_fatal();
        // The base layout declares the tab bar's configured height; one tab group wants less.
        self.sync_tab_bar_height().non_fatal();
        if let Some(client_id) = client_id {
            self.tiled_panes.focus_pane(pane_id, client_id);
        }
        self.refresh_overlay_expansion();
        self.set_should_clear_display_before_rendering();
        self.set_force_render();
        self.senders
            .send_to_pty_writer(PtyWriteInstruction::StartCachingResizes)
            .context("keep pane resizes batched until the screen event ends")?;
        Ok(())
    }

    pub(super) fn prepare_tiled_swap(
        &mut self,
        incoming: Option<&LayoutPane>,
        independent_members: Option<usize>,
        preserve_focus: bool,
        search_backwards: bool,
    ) -> Option<PreparedTiledSwap> {
        self.revalidate_worker_stacks();
        let mut slots = Vec::new();
        let mut owned_lists = HashSet::new();
        for stack in self.worker_stacks.values() {
            let (&root, followers) = stack.members.split_first()?;
            let (representative, followers) = match self.stack_list_id_of_member(&root) {
                Some(id) => {
                    owned_lists.insert(id);
                    (self.stack_lists[&id].visible, vec![])
                },
                None => (root, followers.to_vec()),
            };
            slots.push(WorkerLayoutSlot {
                representative,
                followers,
                member_count: stack.members.len(),
            });
        }
        // Ordinary lists participate pane by pane. Match their hidden members without
        // moving them or changing which member the client sees during a rejected probe.
        let mut ordinary_lists = Vec::new();
        let mut hidden_members = Vec::new();
        for (id, list) in &self.stack_lists {
            if !owned_lists.contains(id) && self.tiled_panes.panes_contain(&list.visible) {
                ordinary_lists.push(*id);
                for member in list
                    .members
                    .iter()
                    .filter(|member| **member != list.visible)
                {
                    hidden_members.push(LayoutPane::existing(
                        self.suppressed_panes.get(member)?.pane.as_ref(),
                    ));
                }
            }
        }
        let followers: usize = slots.iter().map(|s| s.followers.len()).sum();
        let count = self
            .tiled_panes
            .get_panes()
            .count()
            .checked_sub(followers)?
            + hidden_members.len()
            + usize::from(incoming.is_some());
        if let (Some(member_count), Some(pane)) = (independent_members, incoming) {
            slots.push(WorkerLayoutSlot {
                representative: pane.id(),
                followers: vec![],
                member_count,
            });
        }
        let current_first = incoming.is_some() || self.swap_layouts.is_tiled_damaged();
        let (applier, swaps) = self.layout_parts(None);
        let (selection, layout) =
            swaps.find_tiled_layout(count, search_backwards, current_first, |layout| {
                applier
                    .prepare_tiled_relayout(
                        layout,
                        count,
                        &slots,
                        &hidden_members,
                        incoming,
                        preserve_focus,
                    )
                    .ok()
            })?;
        Some(PreparedTiledSwap {
            selection,
            layout,
            ordinary_lists,
        })
    }

    fn apply_prepared_swap(&mut self, prepared: PreparedTiledSwap) {
        self.return_hidden_members_to_grid(prepared.ordinary_lists);
        self.layout_applier(None)
            .apply_prepared_tiled_layout(prepared.layout);
        self.swap_layouts.select_tiled_layout(prepared.selection);
    }

    pub(super) fn place_in_prepared_layout(
        &mut self,
        mut pane: Box<dyn yinz_panes::pane::Pane>,
        mut prepared: PreparedTiledSwap,
        focus: NewPaneFocus,
    ) -> Result<()> {
        self.agent_tab.cleanup_allowed = false;
        self.agent_tab.reserved_layout_slot = false;
        let id = pane.pid();
        pane.set_active_at(std::time::Instant::now());
        self.tiled_panes.add_pane_with_existing_geom(id, pane);
        match focus {
            NewPaneFocus::Client(client) => self.tiled_panes.focus_pane(id, client),
            NewPaneFocus::Shown => prepared.layout.show(id),
            NewPaneFocus::LeftAlone => {},
        }
        self.apply_prepared_swap(prepared);
        self.finish_tiled_relayout()
    }

    pub(super) fn relayout_tiled_panes(&mut self, search_backwards: bool) -> Result<()> {
        self.relayout_tiled_panes_with_focus(search_backwards, false)
    }

    /// Make room in the layout for a pane that was just put in the grid.
    pub(super) fn relayout_tiled_panes_for_new_pane(
        &mut self,
        pane_id: PaneId,
        focus: NewPaneFocus,
    ) -> Result<()> {
        let shown = (focus == NewPaneFocus::Shown).then_some(pane_id);
        self.relayout_tiled_panes_showing(false, false, shown)
    }

    /// `preserve_focus` keeps every client on its pane, whatever focus hint the layout has. If
    /// that cannot be, because two clients focus panes of one stack, they share a pane as usual.
    pub(super) fn relayout_tiled_panes_with_focus(
        &mut self,
        search_backwards: bool,
        preserve_focus: bool,
    ) -> Result<()> {
        self.relayout_tiled_panes_showing(search_backwards, preserve_focus, None)
    }

    fn relayout_tiled_panes_showing(
        &mut self,
        search_backwards: bool,
        preserve_focus: bool,
        shown: Option<PaneId>,
    ) -> Result<()> {
        if self.tiled_panes.has_only_bars() {
            // Every layout has a place for content, which it would give to one of the bars. They
            // stay where they are, and the current layout remains in use for the next pane.
            self.swap_layouts.reset_tiled_damage();
            return self.finish_tiled_relayout();
        }
        let mut prepared = self.prepare_tiled_swap(None, None, preserve_focus, search_backwards);
        if prepared.is_none() && preserve_focus {
            prepared = self.prepare_tiled_swap(None, None, false, search_backwards);
        }
        if let Some(candidate) = &prepared
            && self
                .swap_layouts
                .is_current_clean_tiled_layout(candidate.selection)
        {
            // Cycling found no alternative. Keep the user's current focus and expansion.
            return Ok(());
        }
        if self.tiled_panes.fullscreen_is_active() {
            self.tiled_panes.unset_fullscreen();
        }
        if let Some(mut prepared) = prepared {
            if let Some(shown) = shown {
                prepared.layout.show(shown);
            }
            self.apply_prepared_swap(prepared);
        } else {
            self.swap_layouts.set_is_tiled_damaged();
        }
        self.finish_tiled_relayout()
    }

    fn finish_tiled_relayout(&mut self) -> Result<()> {
        self.tiled_panes.reapply_pane_frames();
        let display_area = self.display_area.get();
        // we do this so that the new swap layout has a chance to pass through the constraint system
        self.tiled_panes.resize(display_area).non_fatal();
        // The layout may have restored the tab bar's configured height. Settle its
        // geometry now so the first render doesn't reapply the layout's focus hint.
        let rows = self.tab_bar_rows();
        if self.tiled_panes.tab_bar_needs_resize(rows) {
            self.tiled_panes.resize_tab_bar(rows).non_fatal();
            LayoutApplier::offset_viewport(
                self.viewport.clone(),
                self.display_area.clone(),
                &mut self.tiled_panes,
                self.pane_frame_style,
            );
        }
        self.sync_stacked_pane_list_mode();
        self.resize_all_stack_list_hidden_members();
        self.refresh_overlay_expansion();
        self.set_should_clear_display_before_rendering();
        self.set_force_render();
        self.senders
            .send_to_pty_writer(PtyWriteInstruction::StartCachingResizes)
            .context("keep pane resizes batched until the screen event ends")?;
        Ok(())
    }
    pub fn previous_swap_layout(&mut self) -> Result<()> {
        let search_backwards = true;
        if self.floating_panes.panes_are_visible() {
            self.relayout_floating_panes(search_backwards)?;
        } else {
            self.relayout_tiled_panes(search_backwards)?;
        }
        self.sync_tab_bar_height().map(drop)
    }
    pub fn next_swap_layout(&mut self) -> Result<()> {
        let search_backwards = false;
        if self.floating_panes.panes_are_visible() {
            self.relayout_floating_panes(search_backwards)?;
        } else {
            self.relayout_tiled_panes(search_backwards)?;
        }
        self.sync_tab_bar_height().map(drop)
    }
}
