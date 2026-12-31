use crate::{
    pane::{PaneGeometry, MIN_TERMINAL_HEIGHT},
    panes::PaneId,
};
use std::collections::{HashMap, HashSet};
use yinz_runtime::errors::prelude::*;
use yinz_types::geometry::SplitDirection;
use yinz_types::pane_size::{Dimension, PaneGeom};

/// Divide a stack's rectangle into title rows and one expanded member. Its row
/// constraint continues to size the entire region in the tiled resizer.
pub fn stack_member_geoms(
    mut region: PaneGeom,
    stack_id: usize,
    members: usize,
    expanded: usize,
) -> impl Iterator<Item = PaneGeom> {
    region.stacked = Some(stack_id);
    let expanded_rows = region
        .rows
        .as_usize()
        .saturating_sub(members.saturating_sub(1));
    (0..members).map(move |index| {
        let mut geom = region;
        if index == expanded {
            geom.rows.set_inner(expanded_rows);
        } else {
            geom.rows = Dimension::fixed(1);
        }
        region.y += geom.rows.as_usize();
        geom
    })
}

/// A percentage on the expanded member sizes the entire stack. A fixed
/// stack keeps the height it spans, including its title rows.
fn stack_bounds(members: &[(PaneId, PaneGeom)]) -> Option<PaneGeom> {
    let (_, first) = members.first()?;
    let (_, last) = members.last()?;
    let height = last.y - first.y + last.rows.as_usize();
    let mut rows = members
        .iter()
        .find(|(_, geom)| geom.is_expanded_in_stack())
        .map(|(_, geom)| geom.rows)
        .filter(|rows| rows.is_percent())
        .unwrap_or_else(|| Dimension::fixed(height));
    rows.set_inner(height);
    Some(PaneGeom {
        x: first.x,
        y: first.y,
        cols: first.cols,
        rows,
        // The resizer treats the whole stack as a single rectangle.
        stacked: None,
        ..Default::default()
    })
}

/// What takes one rectangle of the grid: a pane that is in no stack, or a whole stack.
#[derive(Debug, Clone)]
pub struct PaneUnit {
    pub geom: PaneGeom,
    /// The panes in it, from top to bottom.
    pub pane_ids: Vec<PaneId>,
}

/// The rectangle of the root and of a strip along its side as deep as the neighbors, which must all
/// have the same depth.
///
/// A size that is fixed stays as it is, so it is neither added to another one nor to a percentage.
fn combined_region(
    root: &PaneGeom,
    neighbors: &[PaneUnit],
    direction: SplitDirection,
) -> Result<PaneGeom> {
    let depth = |geom: &PaneGeom| match direction {
        SplitDirection::Vertical => geom.rows,
        SplitDirection::Horizontal => geom.cols,
    };
    let breadth = |geom: &PaneGeom| match direction {
        SplitDirection::Vertical => geom.cols,
        SplitDirection::Horizontal => geom.rows,
    };
    let first = neighbors.first().context("no panes to stack with")?.geom;
    let (Some(root_percent), Some(percent)) =
        (depth(root).as_percent(), depth(&first).as_percent())
    else {
        return Err(anyhow!("panes of a fixed size cannot be combined"));
    };
    let root_is_fixed = breadth(root).is_fixed();
    if (neighbors.len() > 1 && root_is_fixed)
        || neighbors
            .iter()
            .any(|neighbor| breadth(&neighbor.geom).is_fixed() != root_is_fixed)
    {
        return Err(anyhow!("a stack cannot take the place of a fixed size"));
    }
    let mut combined = Dimension::percent(root_percent + percent);
    combined.set_inner(depth(root).as_usize() + depth(&first).as_usize());
    let mut region = *root;
    match direction {
        SplitDirection::Vertical => {
            region.rows = combined;
            region.y = root.y.min(first.y);
        },
        SplitDirection::Horizontal => {
            region.cols = combined;
            region.x = root.x.min(first.x);
        },
    }
    Ok(region)
}

/// Frame and boundary positions, relative to the expanded member and to the stack.
#[derive(Default)]
pub(super) struct StackPositions {
    pub(super) above: HashSet<PaneId>,
    pub(super) below: HashSet<PaneId>,
    pub(super) top: HashSet<PaneId>,
    pub(super) bottom: HashSet<PaneId>,
}

enum StackEnd {
    Top,
    Bottom,
}

pub struct StackedPanes<'a, G: PaneGeometry + ?Sized> {
    panes: super::PaneRefs<'a, G>,
}

impl<'a, G: PaneGeometry + ?Sized> StackedPanes<'a, G> {
    pub fn new(panes: super::PaneRefs<'a, G>) -> Self {
        StackedPanes { panes }
    }

    pub fn new_from_btreemap(
        panes: impl IntoIterator<Item = (&'a PaneId, &'a mut Box<G>)>,
        panes_to_hide: &HashSet<PaneId>,
    ) -> Self {
        Self::new(super::visible_pane_refs(panes, panes_to_hide))
    }

    pub fn move_down(&mut self, source: &PaneId, destination: &PaneId) -> Result<()> {
        self.move_focus(source, destination, StackEnd::Bottom)
    }

    pub fn move_up(&mut self, source: &PaneId, destination: &PaneId) -> Result<()> {
        self.move_focus(source, destination, StackEnd::Top)
    }

    fn move_focus(
        &mut self,
        source: &PaneId,
        destination: &PaneId,
        towards: StackEnd,
    ) -> Result<()> {
        // Moving up enters a different stack from below, and vice versa.
        let (context, entry) = match towards {
            StackEnd::Top => ("Failed to move stacked pane focus up", StackEnd::Bottom),
            StackEnd::Bottom => ("Failed to move stacked pane focus down", StackEnd::Top),
        };
        let (mut from, destination_stack) = {
            let panes = self.panes.borrow();
            (
                panes.get(source).context(context)?.position_and_size(),
                panes
                    .get(destination)
                    .context(context)?
                    .position_and_size()
                    .stacked,
            )
        };
        if from.stacked == destination_stack {
            let mut panes = self.panes.borrow_mut();
            let mut to = from;
            match towards {
                StackEnd::Top => {
                    from.y = from.y + from.rows.as_usize() - 1;
                    to.y -= 1;
                },
                StackEnd::Bottom => to.y += 1,
            }
            from.rows = Dimension::fixed(1);
            panes.get_mut(source).context(context)?.set_geom(from);
            let pane = panes.get_mut(destination).context(context)?;
            to.logical_position = pane.position_and_size().logical_position;
            pane.set_geom(to);
        } else if destination_stack.is_some() {
            self.expand_stack_end(destination, entry)?;
        }
        Ok(())
    }

    /// Transfer the expanded member's height before the caller shifts the affected titles.
    fn transfer_height(
        &self,
        (from_id, mut from): (PaneId, PaneGeom),
        (to_id, mut to): (PaneId, PaneGeom),
        context: &'static str,
    ) -> Result<()> {
        let mut panes = self.panes.borrow_mut();
        to.rows = from.rows;
        panes.get_mut(&to_id).context(context)?.set_geom(to);
        from.rows = Dimension::fixed(1);
        panes.get_mut(&from_id).context(context)?.set_geom(from);
        Ok(())
    }

    pub fn expand_pane(&mut self, pane_id: &PaneId) -> Result<Vec<PaneId>> {
        let context = "Failed to focus stacked pane";
        let stack = self.positions_in_stack(pane_id).context(context)?;
        let expanded = self.position_of_flexible_pane(&stack).context(context)?;
        let target = stack
            .iter()
            .position(|(id, _)| id == pane_id)
            .context(context)?;
        if target != expanded {
            self.transfer_height(stack[expanded], stack[target], context)?;
            let mut panes = self.panes.borrow_mut();
            // Only members between the two positions, including the lower one, move.
            let moving = &stack[expanded.min(target) + 1..=expanded.max(target)];
            let shift = stack[expanded].1.rows.as_usize() - 1;
            for (id, _) in moving {
                let pane = panes.get_mut(id).context(context)?;
                let mut geom = pane.position_and_size();
                if target < expanded {
                    geom.y += shift;
                } else {
                    geom.y -= shift;
                }
                pane.set_geom(geom);
            }
        }
        Ok(stack.into_iter().map(|(id, _)| id).collect())
    }

    pub fn flexible_pane_id_in_stack(&self, pane_id_in_stack: &PaneId) -> Option<PaneId> {
        let all_stacked_pane_positions = self.positions_in_stack(pane_id_in_stack).ok()?;
        all_stacked_pane_positions
            .iter()
            .find(|(_pid, p)| p.is_expanded_in_stack())
            .map(|(pid, _p)| *pid)
    }
    pub fn position_and_size_of_stack(&self, id: &PaneId) -> Option<PaneGeom> {
        self.stack_geometry(id).map(|(geom, _)| geom)
    }

    /// The whole stack and the minimum number of rows it needs, one per member.
    pub(super) fn stack_geometry(&self, id: &PaneId) -> Option<(PaneGeom, usize)> {
        let members = self.positions_in_stack(id).ok()?;
        Some((stack_bounds(&members)?, members.len()))
    }

    pub fn resize_panes_in_stack(&mut self, id: &PaneId, region: PaneGeom) -> Result<()> {
        let context = "Failed to resize panes in stack";
        let members = self.positions_in_stack(id).context(context)?;
        let open = self.position_of_flexible_pane(&members)?;
        let stack_id = members[open].1.stacked.context(context)?;
        // Check the expanded member has at least one row before moving any title.
        if region.rows.as_usize() < members.len() {
            return Err(anyhow!("fewer rows than stack members"));
        }
        let geoms = stack_member_geoms(region, stack_id, members.len(), open);
        let mut panes = self.panes.borrow_mut();
        for (index, ((id, previous), mut geom)) in members.iter().zip(geoms).enumerate() {
            // Only the expanded member adopts the region's row constraint.
            if index != open {
                geom.rows = previous.rows;
                geom.is_pinned = previous.is_pinned;
            }
            geom.logical_position = previous.logical_position;
            panes.get_mut(id).context(context)?.set_geom(geom);
        }
        Ok(())
    }

    fn pane_is_one_liner(&self, id: &PaneId) -> Result<bool> {
        let err_context = || "Cannot determine if pane is one liner or not".to_string();
        let panes = self.panes.borrow();
        let pane_to_close = panes.get(id).with_context(err_context)?;
        Ok(pane_to_close.position_and_size().is_collapsed_in_stack())
    }
    fn positions_in_stack(&self, id: &PaneId) -> Result<Vec<(PaneId, PaneGeom)>> {
        let panes = self.panes.borrow();
        let target = panes
            .get(id)
            .context("Failed to find stacked panes")?
            .position_and_size();
        let mut members: Vec<_> = panes
            .iter()
            .filter_map(|(id, pane)| {
                let geom = pane.position_and_size();
                (geom.is_stacked()
                    && geom.stacked == target.stacked
                    && geom.x == target.x
                    && geom.cols == target.cols)
                    .then_some((*id, geom))
            })
            .collect();
        members.sort_by_key(|(_, geom)| geom.y);
        Ok(members)
    }

    fn position_of_current_pane(
        &self,
        all_stacked_pane_positions: &[(PaneId, PaneGeom)],
        pane_to_close: &G,
    ) -> Result<usize> {
        let err_context = || "Failed to find position of current pane".to_string();
        all_stacked_pane_positions
            .iter()
            .position(|(pid, _p)| pid == &pane_to_close.pid())
            .with_context(err_context)
    }
    fn position_of_flexible_pane(
        &self,
        all_stacked_pane_positions: &[(PaneId, PaneGeom)],
    ) -> Result<usize> {
        let err_context = || "Failed to find position of flexible pane".to_string();
        all_stacked_pane_positions
            .iter()
            .position(|(_pid, p)| p.is_expanded_in_stack())
            .with_context(err_context)
    }
    pub fn fill_space_over_pane_in_stack(&mut self, id: &PaneId) -> Result<bool> {
        if self.pane_is_one_liner(id)? {
            self.fill_space_over_one_liner_pane(id)
        } else {
            self.fill_space_over_visible_stacked_pane(id)
        }
    }
    /// Walk each stack once for both the title rows and its outside borders.
    pub(super) fn stack_positions(&self) -> Result<StackPositions> {
        let mut positions = StackPositions::default();
        let mut seen = HashSet::new();
        for (id, pane) in self.panes.borrow().iter() {
            if !pane.position_and_size().is_stacked() || seen.contains(id) {
                continue;
            }
            let members = self.positions_in_stack(id)?;
            let mut expanded = false;
            for (id, geom) in &members {
                seen.insert(*id);
                if geom.is_expanded_in_stack() {
                    expanded = true;
                } else if expanded {
                    positions.below.insert(*id);
                } else {
                    positions.above.insert(*id);
                }
            }
            // With only titles visible there is no expanded pane to draw a border around.
            if expanded {
                positions.top.insert(members[0].0);
                positions.bottom.insert(members[members.len() - 1].0);
            }
        }
        Ok(positions)
    }

    pub fn make_room_for_new_pane(&mut self) -> Result<PaneGeom> {
        let id = {
            let panes = self.panes.borrow();
            let candidates = panes.iter().filter_map(|(id, pane)| {
                pane.position_and_size()
                    .is_expanded_in_stack()
                    .then_some(*id)
            });
            self.stack_with_room(candidates, "Failed to get positions in stack")?
        };
        self.make_room_at_bottom(id)
    }

    pub fn make_room_for_new_pane_in_stack(&mut self, pane_id: &PaneId) -> Result<PaneGeom> {
        let id = self.stack_with_room([*pane_id], "Failed to add pane to stack")?;
        self.make_room_at_bottom(id)
    }

    /// Visit stacks in candidate order and members from top to bottom.
    fn stack_with_room(
        &self,
        candidates: impl IntoIterator<Item = PaneId>,
        context: &'static str,
    ) -> Result<PaneId> {
        for candidate in candidates {
            let members = self.positions_in_stack(&candidate).context(context)?;
            if let Some((id, _)) = members.into_iter().find(|(_, geom)| {
                geom.is_expanded_in_stack() && geom.rows.as_usize() > MIN_TERMINAL_HEIGHT
            }) {
                return Ok(id);
            }
        }
        Err(anyhow!("Not enough room for another pane!"))
    }

    /// Collapse the last member. The new pane takes the rest of its rows
    /// and inherits the stack's constraint.
    fn make_room_at_bottom(&mut self, id: PaneId) -> Result<PaneGeom> {
        self.expand_stack_end(&id, StackEnd::Bottom)?;
        let stack = self.positions_in_stack(&id)?;
        let expanded = self.position_of_flexible_pane(&stack)?;
        let (last, mut title) = stack[expanded];
        let mut new_pane = title;
        new_pane.rows.decrease_inner(1);
        new_pane.y += 1;
        title.rows = Dimension::fixed(1);
        self.panes
            .borrow_mut()
            .get_mut(&last)
            .context("Failed to add pane to stack")?
            .set_geom(title);
        Ok(new_pane)
    }
    pub fn room_left_in_stack_of_pane_id(&self, pane_id: &PaneId) -> Option<usize> {
        let members = self.positions_in_stack(pane_id).ok()?;
        let (_, open) = members
            .iter()
            .find(|(_, geom)| geom.is_expanded_in_stack())?;
        Some(open.rows.as_usize().saturating_sub(MIN_TERMINAL_HEIGHT))
    }
    pub fn new_stack(&self, root_pane_id: PaneId, pane_count_in_stack: usize) -> Vec<PaneGeom> {
        let panes = self.panes.borrow();
        let Some(root) = panes.get(&root_pane_id) else {
            log::error!("Cannot create a stack of {pane_count_in_stack} panes: root pane {root_pane_id:?} not found");
            return vec![];
        };
        stack_member_geoms(
            root.position_and_size(),
            self.next_stack_id(),
            pane_count_in_stack,
            pane_count_in_stack.saturating_sub(1),
        )
        .collect()
    }
    /// The unit `pane_id` is in. The rectangle of a stack has its height and row constraint, and
    /// no stack ID.
    fn unit_of(&self, pane_id: &PaneId) -> Result<PaneUnit> {
        let geom = self
            .panes
            .borrow()
            .get(pane_id)
            .with_context(|| format!("no tiled pane with ID {pane_id:?} found"))?
            .position_and_size();
        if !geom.is_stacked() {
            return Ok(PaneUnit {
                geom,
                pane_ids: vec![*pane_id],
            });
        }
        let members = self.positions_in_stack(pane_id)?;
        Ok(PaneUnit {
            geom: stack_bounds(&members).with_context(|| format!("no stack around {pane_id:?}"))?,
            pane_ids: members.into_iter().map(|(id, _)| id).collect(),
        })
    }
    /// The units that hold `pane_ids`, each of them once.
    pub fn units_of(&self, pane_ids: &[PaneId]) -> Result<Vec<PaneUnit>> {
        let mut units: Vec<PaneUnit> = vec![];
        for pane_id in pane_ids {
            if !units.iter().any(|unit| unit.pane_ids.contains(pane_id)) {
                units.push(self.unit_of(pane_id)?);
            }
        }
        Ok(units)
    }
    /// Give a unit another rectangle, with all the panes in it.
    pub fn set_unit_geom(&mut self, unit: &PaneUnit, geom: PaneGeom) -> Result<()> {
        let first = unit.pane_ids.first().context("a unit without panes")?;
        if unit.pane_ids.len() > geom.rows.as_usize() {
            return Err(anyhow!(
                "{} panes do not fit in {} rows",
                unit.pane_ids.len(),
                geom.rows.as_usize()
            ));
        }
        let is_stacked = self
            .panes
            .borrow()
            .get(first)
            .is_some_and(|pane| pane.position_and_size().is_stacked());
        if is_stacked {
            return self.resize_panes_in_stack(first, geom);
        }
        self.panes
            .borrow_mut()
            .get_mut(first)
            .with_context(|| format!("no tiled pane with ID {first:?} found"))?
            .set_geom(geom);
        Ok(())
    }
    /// Make one stack of the root pane, the panes next to it along `direction`, and the panes both
    /// are stacked with. It takes the root's rectangle and, on the side of the neighbors, as much
    /// as one of them is deep, along the whole side of the root. The root is the open member.
    ///
    /// Nothing changes on an error.
    pub(super) fn combine_to_stack(
        &mut self,
        root_pane_id: &PaneId,
        neighboring_pane_ids: &[PaneId],
        direction: SplitDirection,
    ) -> Result<()> {
        let root = self.unit_of(root_pane_id)?;
        let neighbors = self.units_of(neighboring_pane_ids)?;
        let region = combined_region(&root.geom, &neighbors, direction)?;
        let mut members: Vec<(PaneId, PaneGeom)> = {
            let panes = self.panes.borrow();
            std::iter::once(&root)
                .chain(&neighbors)
                .flat_map(|unit| &unit.pane_ids)
                .filter_map(|id| Some((*id, panes.get(id)?.position_and_size())))
                .collect()
        };
        if members.len() > region.rows.as_usize() {
            return Err(anyhow!(
                "a stack of {} panes does not fit in {} rows",
                members.len(),
                region.rows.as_usize()
            ));
        }
        members.sort_by_key(|(_, geom)| match direction {
            SplitDirection::Vertical => (geom.y, geom.x),
            SplitDirection::Horizontal => (geom.x, geom.y),
        });
        let open = members
            .iter()
            .position(|(id, _)| id == root_pane_id)
            .context("the root pane is not in its own stack")?;
        self.apply_stack_geoms(region, self.next_stack_id(), &members, open);
        Ok(())
    }

    fn apply_stack_geoms(
        &self,
        region: PaneGeom,
        stack_id: usize,
        members: &[(PaneId, PaneGeom)],
        open: usize,
    ) {
        let geoms = stack_member_geoms(region, stack_id, members.len(), open);
        let mut panes = self.panes.borrow_mut();
        for ((pane_id, old_geom), mut geom) in members.iter().zip(geoms) {
            geom.logical_position = old_geom.logical_position;
            if let Some(pane) = panes.get_mut(pane_id) {
                pane.set_geom(geom);
            }
        }
    }

    pub fn break_pane_out_of_stack(&mut self, pane_id: &PaneId) -> Option<Vec<PaneId>> {
        let members = self.positions_in_stack(pane_id).unwrap_or_default();
        let Some(mut remaining) = stack_bounds(&members) else {
            log::error!("Could not find stack size for pane id: {:?}", pane_id);
            return None;
        };
        // Keep the expanded member in the stack. Take the top pane only
        // when the bottom pane is expanded.
        let mut detached = remaining;
        detached.rows = remaining.rows.split_out(members.len() as f64);
        let ((detached_id, _), members) = if members.last()?.1.is_expanded_in_stack() {
            remaining.y += detached.rows.as_usize();
            members.split_first()?
        } else {
            detached.y += remaining.rows.as_usize();
            members.split_last()?
        };
        // Check both rectangles before moving any pane.
        if detached.rows.as_usize() == 0 || remaining.rows.as_usize() < members.len() {
            return None;
        }
        let stack_id = members.first()?.1.stacked?;
        let open = self.position_of_flexible_pane(members).ok()?;
        self.set_geom_of_broken_out_pane(*detached_id, detached);
        if let [(last, _)] = members {
            self.set_geom_of_broken_out_pane(*last, remaining);
        } else {
            self.apply_stack_geoms(remaining, stack_id, members, open);
        }
        Some(
            std::iter::once(*detached_id)
                .chain(members.iter().map(|(id, _)| *id))
                .collect(),
        )
    }
    pub fn next_stack_id(&self) -> usize {
        let mut highest_stack_id = 0;
        let panes = self.panes.borrow();
        for pane in panes.values() {
            if let Some(stack_id) = pane.position_and_size().stacked {
                highest_stack_id = std::cmp::max(highest_stack_id, stack_id + 1);
            }
        }
        highest_stack_id
    }
    pub fn positions_and_sizes_of_all_stacks(&self) -> Option<HashMap<usize, PaneGeom>> {
        let panes = self.panes.borrow();
        let mut positions_and_sizes_of_all_stacks = HashMap::new();
        for pane in panes.values() {
            if let Some(stack_id) = pane.current_geom().stacked
                && let std::collections::hash_map::Entry::Vacant(e) =
                    positions_and_sizes_of_all_stacks.entry(stack_id)
            {
                e.insert(self.position_and_size_of_stack(&pane.pid())?);
            }
        }
        Some(positions_and_sizes_of_all_stacks)
    }
    pub fn pane_ids_in_stack(&self, stack_id: usize) -> Vec<PaneId> {
        let panes = self.panes.borrow();
        let mut pane_ids_in_stack = vec![];
        for pane in panes.values() {
            if pane.current_geom().stacked == Some(stack_id) {
                pane_ids_in_stack.push(pane.pid());
            }
        }
        pane_ids_in_stack
    }
    fn set_geom_of_broken_out_pane(
        &self,
        pane_id_to_break_out: PaneId,
        mut position_and_size: PaneGeom,
    ) {
        let mut panes = self.panes.borrow_mut();
        if let Some(pane_to_break_out) = panes.get_mut(&pane_id_to_break_out) {
            let logical_position_of_pane = pane_to_break_out.current_geom().logical_position;
            position_and_size.logical_position = logical_position_of_pane;
            position_and_size.stacked = None;
            pane_to_break_out.set_geom(position_and_size);
        }
    }
    fn fill_space_over_one_liner_pane(&mut self, id: &PaneId) -> Result<bool> {
        let stack = self.positions_in_stack(id)?;
        let mut panes = self.panes.borrow_mut();
        let closing = panes
            .get(id)
            .context("Failed to position_of_current_and_flexible_pane")?;
        let index = self.position_of_current_pane(&stack, closing)?;
        let expanded = self.position_of_flexible_pane(&stack)?;
        let err_context = if index > expanded {
            "Failed to fill_space_over_one_liner_pane_above_flexible_pane"
        } else {
            "Failed to fill_space_over_one_liner_pane_below_flexible_pane"
        };
        let pane = panes.get_mut(&stack[expanded].0).context(err_context)?;
        let mut geom = pane.position_and_size();
        geom.rows.increase_inner(1);
        pane.set_geom(geom);

        // Below the expanded pane only the intervening titles move down.
        // Above it, the expanded pane itself must move up as well.
        let moving = if index > expanded {
            &stack[expanded + 1..index]
        } else {
            &stack[index + 1..=expanded]
        };
        for (pid, _) in moving {
            let pane = panes.get_mut(pid).context(err_context)?;
            let mut geom = pane.position_and_size();
            geom.y = if index > expanded {
                geom.y + 1
            } else {
                geom.y.saturating_sub(1)
            };
            pane.set_geom(geom);
        }
        Ok(true)
    }

    fn fill_space_over_visible_stacked_pane(&mut self, id: &PaneId) -> Result<bool> {
        let err_context = "Failed to fill_space_over_visible_stacked_pane";
        let stack = self.positions_in_stack(id)?;
        let mut panes = self.panes.borrow_mut();
        let closing = panes.get(id).context(err_context)?;
        let index = self.position_of_current_pane(&stack, closing)?;
        let mut geom = closing.position_and_size();
        // Prefer the member below. If the last pane closed, include the
        // title row immediately above it in the replacement's rectangle.
        let replacement = if let Some((below, _)) = stack.get(index + 1) {
            below
        } else if index > 0 {
            geom.y -= 1;
            &stack[index - 1].0
        } else {
            return Ok(false);
        };
        geom.rows.increase_inner(1);
        if stack.len() == 2 {
            geom.stacked = None;
        }
        let pane = panes.get_mut(replacement).context(err_context)?;
        geom.logical_position = pane.position_and_size().logical_position;
        pane.set_geom(geom);
        Ok(true)
    }

    fn expand_stack_end(&mut self, id: &PaneId, end: StackEnd) -> Result<()> {
        let context = "Failed to make_lowest_pane_flexible";
        let stack = self.positions_in_stack(id)?;
        let expanded = self.position_of_flexible_pane(&stack)?;
        let target = match end {
            StackEnd::Top => 0,
            StackEnd::Bottom => stack.len() - 1,
        };
        if expanded == target {
            return Ok(());
        }

        self.transfer_height(stack[expanded], stack[target], context)?;
        let height = stack[expanded].1.rows.as_usize();
        let mut panes = self.panes.borrow_mut();
        // Expanding the top rebuilds every row below it. Expanding the bottom
        // only pulls up the titles below the previously expanded member.
        for (index, (id, _)) in stack.iter().enumerate().skip(target.min(expanded) + 1) {
            let pane = panes.get_mut(id).context(context)?;
            let mut geom = pane.position_and_size();
            geom.y = match end {
                StackEnd::Top => stack[0].1.y + height + (index - 1),
                StackEnd::Bottom => geom.y.saturating_sub(height - 1),
            };
            pane.set_geom(geom);
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "./unit/stacked_panes_tests.rs"]
mod stacked_panes_tests;
