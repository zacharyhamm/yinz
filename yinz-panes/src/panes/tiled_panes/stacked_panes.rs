use crate::{
    pane::{PaneGeometry, MIN_TERMINAL_HEIGHT},
    panes::PaneId,
};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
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

pub struct StackedPanes<'a, G: PaneGeometry + ?Sized> {
    panes: Rc<RefCell<HashMap<PaneId, &'a mut G>>>,
}

impl<'a, G: PaneGeometry + ?Sized> StackedPanes<'a, G> {
    pub fn new(panes: Rc<RefCell<HashMap<PaneId, &'a mut G>>>) -> Self {
        StackedPanes { panes }
    }
    pub fn new_from_btreemap(
        panes: impl IntoIterator<Item = (&'a PaneId, &'a mut Box<G>)>,
        panes_to_hide: &HashSet<PaneId>,
    ) -> Self {
        let panes: HashMap<_, _> = panes
            .into_iter()
            .filter(|(p_id, _)| !panes_to_hide.contains(p_id))
            .map(|(p_id, p)| (*p_id, p.as_mut()))
            .collect();
        let panes = Rc::new(RefCell::new(panes));
        StackedPanes { panes }
    }
    pub fn move_down(
        &mut self,
        source_pane_id: &PaneId,
        destination_pane_id: &PaneId,
    ) -> Result<()> {
        let err_context = || "Failed to move stacked pane focus down".to_string();
        let source_pane_stack_id = self
            .panes
            .borrow()
            .get(source_pane_id)
            .with_context(err_context)?
            .position_and_size()
            .stacked;
        let destination_pane_stack_id = self
            .panes
            .borrow()
            .get(destination_pane_id)
            .with_context(err_context)?
            .position_and_size()
            .stacked;
        if source_pane_stack_id == destination_pane_stack_id {
            let mut panes = self.panes.borrow_mut();
            let source_pane = panes.get_mut(source_pane_id).with_context(err_context)?;
            let mut source_pane_geom = source_pane.position_and_size();
            let mut destination_pane_geom = source_pane_geom;
            destination_pane_geom.y = source_pane_geom.y + 1;
            source_pane_geom.rows = Dimension::fixed(1);
            source_pane.set_geom(source_pane_geom);
            let destination_pane = panes
                .get_mut(destination_pane_id)
                .with_context(err_context)?;
            destination_pane_geom.logical_position =
                destination_pane.position_and_size().logical_position;
            destination_pane.set_geom(destination_pane_geom);
        } else if destination_pane_stack_id.is_some() {
            // we're moving down to the highest pane in the stack, we need to expand it and shrink the
            // expanded stack pane
            self.make_highest_pane_in_stack_flexible(destination_pane_id)?;
        }
        Ok(())
    }
    pub fn move_up(&mut self, source_pane_id: &PaneId, destination_pane_id: &PaneId) -> Result<()> {
        let err_context = || "Failed to move stacked pane focus up".to_string();
        let source_pane_stack_id = self
            .panes
            .borrow()
            .get(source_pane_id)
            .with_context(err_context)?
            .position_and_size()
            .stacked;
        let destination_pane_stack_id = self
            .panes
            .borrow()
            .get(destination_pane_id)
            .with_context(err_context)?
            .position_and_size()
            .stacked;
        if source_pane_stack_id == destination_pane_stack_id {
            let mut panes = self.panes.borrow_mut();
            let source_pane = panes.get_mut(source_pane_id).with_context(err_context)?;
            let mut source_pane_geom = source_pane.position_and_size();
            let mut destination_pane_geom = source_pane_geom;
            source_pane_geom.y = (source_pane_geom.y + source_pane_geom.rows.as_usize()) - 1; // -1 because we want to be at the last line of the source pane, not the next line over
            source_pane_geom.rows = Dimension::fixed(1);
            source_pane.set_geom(source_pane_geom);
            destination_pane_geom.y -= 1;
            let destination_pane = panes
                .get_mut(destination_pane_id)
                .with_context(err_context)?;
            destination_pane_geom.logical_position =
                destination_pane.position_and_size().logical_position;
            destination_pane.set_geom(destination_pane_geom);
        } else if destination_pane_stack_id.is_some() {
            // we're moving up to the lowest pane in the stack, we need to expand it and shrink the
            // expanded stack pane
            self.make_lowest_pane_in_stack_flexible(destination_pane_id)?;
        }
        Ok(())
    }
    pub fn expand_pane(&mut self, pane_id: &PaneId) -> Result<Vec<PaneId>> {
        // returns all the pane ids in the stack
        let err_context = || "Failed to focus stacked pane".to_string();
        let all_stacked_pane_positions =
            self.positions_in_stack(pane_id).with_context(err_context)?;

        let position_of_flexible_pane = self
            .position_of_flexible_pane(&all_stacked_pane_positions)
            .with_context(err_context)?;
        let (flexible_pane_id, mut flexible_pane) = *all_stacked_pane_positions
            .get(position_of_flexible_pane)
            .with_context(err_context)?;
        if flexible_pane_id != *pane_id {
            let mut panes = self.panes.borrow_mut();
            let height_of_flexible_pane = all_stacked_pane_positions
                .get(position_of_flexible_pane)
                .map(|(_pid, p)| p.rows)
                .with_context(err_context)?;
            let position_of_pane_to_focus = all_stacked_pane_positions
                .iter()
                .position(|(pid, _p)| pid == pane_id)
                .with_context(err_context)?;
            let (_, mut pane_to_focus) = *all_stacked_pane_positions
                .get(position_of_pane_to_focus)
                .with_context(err_context)?;
            pane_to_focus.rows = height_of_flexible_pane;
            panes
                .get_mut(pane_id)
                .with_context(err_context)?
                .set_geom(pane_to_focus);
            flexible_pane.rows = Dimension::fixed(1);
            panes
                .get_mut(&flexible_pane_id)
                .with_context(err_context)?
                .set_geom(flexible_pane);

            for (i, (pid, _position)) in all_stacked_pane_positions.iter().enumerate() {
                if i > position_of_pane_to_focus && i <= position_of_flexible_pane {
                    // the flexible pane has moved up the stack, we need to push this pane down
                    let pane = panes.get_mut(pid).with_context(err_context)?;
                    let mut pane_position_and_size = pane.position_and_size();
                    pane_position_and_size.y += height_of_flexible_pane.as_usize() - 1;
                    pane.set_geom(pane_position_and_size);
                } else if i > position_of_flexible_pane && i <= position_of_pane_to_focus {
                    // the flexible pane has moved down the stack, we need to pull this pane up
                    let pane = panes.get_mut(pid).with_context(err_context)?;
                    let mut pane_position_and_size = pane.position_and_size();
                    pane_position_and_size.y -= height_of_flexible_pane.as_usize() - 1;
                    pane.set_geom(pane_position_and_size);
                }
            }
        }
        Ok(all_stacked_pane_positions
            .iter()
            .map(|(pane_id, _pane_position)| *pane_id)
            .collect())
    }
    pub fn flexible_pane_id_in_stack(&self, pane_id_in_stack: &PaneId) -> Option<PaneId> {
        let all_stacked_pane_positions = self.positions_in_stack(pane_id_in_stack).ok()?;
        all_stacked_pane_positions
            .iter()
            .find(|(_pid, p)| p.is_expanded_in_stack())
            .map(|(pid, _p)| *pid)
    }
    pub fn position_and_size_of_stack(&self, id: &PaneId) -> Option<PaneGeom> {
        let all_stacked_pane_positions = self.positions_in_stack(id).ok()?;
        let (_, first_pane_in_stack) = all_stacked_pane_positions.first()?;
        let (_, last_pane_in_stack) = all_stacked_pane_positions.last()?;
        let full_stack_height =
            (last_pane_in_stack.y - first_pane_in_stack.y) + last_pane_in_stack.rows.as_usize();
        // The expanded member's constraint is the whole stack's. A fixed-height stack is pinned to
        // the rows it spans, so the pane resizer keeps it at that height.
        let mut rows = match self.position_of_flexible_pane(&all_stacked_pane_positions) {
            Ok(position) => match all_stacked_pane_positions.get(position)?.1.rows {
                rows if rows.is_percent() => rows,
                _ => Dimension::fixed(full_stack_height),
            },
            Err(_) => Dimension::fixed(full_stack_height),
        };
        rows.set_inner(full_stack_height);
        Some(PaneGeom {
            y: first_pane_in_stack.y,
            x: first_pane_in_stack.x,
            cols: first_pane_in_stack.cols,
            rows,
            stacked: None, // important because otherwise the minimum stack size will not be
            // respected
            ..Default::default()
        })
    }
    pub fn increase_stack_height(&mut self, id: &PaneId, percent: f64) -> Result<()> {
        let err_context = || "Failed to increase_stack_height".to_string();
        let all_stacked_pane_positions = self.positions_in_stack(id).with_context(err_context)?;
        let position_of_flexible_pane = self
            .position_of_flexible_pane(&all_stacked_pane_positions)
            .with_context(err_context)?;
        let (flexible_pane_id, _flexible_pane) = all_stacked_pane_positions
            .get(position_of_flexible_pane)
            .with_context(err_context)?;
        self.panes
            .borrow_mut()
            .get_mut(flexible_pane_id)
            .with_context(err_context)?
            .increase_height(percent);
        Ok(())
    }
    pub fn reduce_stack_height(&mut self, id: &PaneId, percent: f64) -> Result<()> {
        let err_context = || "Failed to increase_stack_height".to_string();
        let all_stacked_pane_positions = self.positions_in_stack(id).with_context(err_context)?;
        let position_of_flexible_pane = self
            .position_of_flexible_pane(&all_stacked_pane_positions)
            .with_context(err_context)?;
        let (flexible_pane_id, _flexible_pane) = all_stacked_pane_positions
            .get(position_of_flexible_pane)
            .with_context(err_context)?;
        self.panes
            .borrow_mut()
            .get_mut(flexible_pane_id)
            .with_context(err_context)?
            .reduce_height(percent);
        Ok(())
    }
    pub fn min_stack_height(&mut self, id: &PaneId) -> Result<usize> {
        let err_context = || "Failed to increase_stack_height".to_string();
        let all_stacked_pane_positions = self.positions_in_stack(id).with_context(err_context)?;
        Ok(all_stacked_pane_positions.len())
    }
    pub fn resize_panes_in_stack(
        &mut self,
        id: &PaneId,
        new_full_stack_geom: PaneGeom,
    ) -> Result<()> {
        let err_context = || "Failed to resize panes in stack".to_string();
        let all_stacked_pane_positions = self.positions_in_stack(id).with_context(err_context)?;
        let position_of_flexible_pane =
            self.position_of_flexible_pane(&all_stacked_pane_positions)?;
        let (_flexible_pane_id, flexible_pane) = all_stacked_pane_positions
            .get(position_of_flexible_pane)
            .with_context(err_context)?;
        let new_rows = new_full_stack_geom.rows.as_usize();

        let adjust_stack_geoms = |new_flexible_pane_geom: PaneGeom| -> Result<()> {
            let new_flexible_pane_geom_rows = new_flexible_pane_geom.rows.as_usize();
            for (i, (pane_id, pane_geom)) in all_stacked_pane_positions.iter().enumerate() {
                let mut new_pane_geom = if i == position_of_flexible_pane {
                    new_flexible_pane_geom
                } else {
                    *pane_geom
                };
                new_pane_geom.x = new_full_stack_geom.x;
                new_pane_geom.cols = new_full_stack_geom.cols;
                if i <= position_of_flexible_pane {
                    new_pane_geom.y = new_full_stack_geom.y + i;
                } else {
                    new_pane_geom.y = new_full_stack_geom.y + i + (new_flexible_pane_geom_rows - 1);
                }
                self.panes
                    .borrow_mut()
                    .get_mut(pane_id)
                    .with_context(err_context)?
                    .set_geom(new_pane_geom);
            }
            Ok(())
        };
        let new_rows_for_flexible_pane =
            new_rows.saturating_sub(all_stacked_pane_positions.len()) + 1;
        let mut new_flexible_pane_geom = new_full_stack_geom;
        new_flexible_pane_geom.stacked = flexible_pane.stacked;
        new_flexible_pane_geom.logical_position = flexible_pane.logical_position;
        new_flexible_pane_geom
            .rows
            .set_inner(new_rows_for_flexible_pane);
        adjust_stack_geoms(new_flexible_pane_geom)?;
        Ok(())
    }
    fn pane_is_one_liner(&self, id: &PaneId) -> Result<bool> {
        let err_context = || "Cannot determine if pane is one liner or not".to_string();
        let panes = self.panes.borrow();
        let pane_to_close = panes.get(id).with_context(err_context)?;
        Ok(pane_to_close.position_and_size().is_collapsed_in_stack())
    }
    fn positions_in_stack(&self, id: &PaneId) -> Result<Vec<(PaneId, PaneGeom)>> {
        // find the full stack of panes around the given id, sorted by pane location top to bottom
        let err_context = || "Failed to find stacked panes".to_string();
        let panes = self.panes.borrow();
        let pane_in_stack = panes.get(id).with_context(err_context)?;
        let stack_id = pane_in_stack.position_and_size().stacked;
        let mut all_stacked_pane_positions: Vec<(PaneId, PaneGeom)> = panes
            .iter()
            .filter(|(_pid, p)| {
                p.position_and_size().is_stacked() && p.position_and_size().stacked == stack_id
            })
            .filter(|(_pid, p)| {
                p.position_and_size().x == pane_in_stack.position_and_size().x
                    && p.position_and_size().cols == pane_in_stack.position_and_size().cols
            })
            .map(|(pid, p)| (*pid, p.position_and_size()))
            .collect();
        all_stacked_pane_positions.sort_by_key(|(_a_pid, a)| a.y);
        Ok(all_stacked_pane_positions)
    }
    fn position_of_current_and_flexible_pane(
        &self,
        current_pane_id: &PaneId,
    ) -> Result<(usize, usize)> {
        // (current_pane, flexible_pane)
        let err_context = || "Failed to position_of_current_and_flexible_pane".to_string();
        let all_stacked_pane_positions = self.positions_in_stack(current_pane_id)?;
        let panes = self.panes.borrow();
        let pane_to_close = panes.get(current_pane_id).with_context(err_context)?;
        let position_of_current_pane =
            self.position_of_current_pane(&all_stacked_pane_positions, pane_to_close)?;
        let position_of_flexible_pane =
            self.position_of_flexible_pane(&all_stacked_pane_positions)?;
        Ok((position_of_current_pane, position_of_flexible_pane))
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
    pub fn stacked_pane_ids_under_and_over_flexible_panes(
        &self,
    ) -> Result<(HashSet<PaneId>, HashSet<PaneId>)> {
        let mut stacked_pane_ids_under_flexible_panes = HashSet::new();
        let mut stacked_pane_ids_over_flexible_panes = HashSet::new();
        let mut seen = HashSet::new();
        let pane_ids_in_stacks: Vec<PaneId> = {
            self.panes
                .borrow()
                .iter()
                .filter(|(_p_id, p)| p.position_and_size().is_stacked())
                .map(|(p_id, _p)| *p_id)
                .collect()
        };
        for pane_id in pane_ids_in_stacks {
            if !seen.contains(&pane_id) {
                let mut current_pane_is_above_stack = true;
                let positions_in_stack = self.positions_in_stack(&pane_id)?;
                for (pane_id, pane_geom) in positions_in_stack {
                    seen.insert(pane_id);
                    if pane_geom.is_expanded_in_stack() {
                        // this is the flexible pane
                        current_pane_is_above_stack = false;
                        continue;
                    }
                    if current_pane_is_above_stack {
                        stacked_pane_ids_over_flexible_panes.insert(pane_id);
                    } else {
                        stacked_pane_ids_under_flexible_panes.insert(pane_id);
                    }
                }
                seen.insert(pane_id);
            }
        }
        Ok((
            stacked_pane_ids_under_flexible_panes,
            stacked_pane_ids_over_flexible_panes,
        ))
    }
    pub fn stacked_pane_ids_on_top_and_bottom_of_stacks(
        &self,
    ) -> Result<(HashSet<PaneId>, HashSet<PaneId>)> {
        let mut stacked_pane_ids_on_top_of_stacks = HashSet::new();
        let mut stacked_pane_ids_on_bottom_of_stacks = HashSet::new();
        let all_stacks = self.get_all_stacks()?;
        for stack in all_stacks {
            if let Some((first_pane_id, _pane)) = stack.first() {
                stacked_pane_ids_on_top_of_stacks.insert(*first_pane_id);
            }
            if let Some((last_pane_id, _pane)) = stack.iter().last() {
                stacked_pane_ids_on_bottom_of_stacks.insert(*last_pane_id);
            }
        }
        Ok((
            stacked_pane_ids_on_top_of_stacks,
            stacked_pane_ids_on_bottom_of_stacks,
        ))
    }
    pub fn make_room_for_new_pane(&mut self) -> Result<PaneGeom> {
        let err_context = || "Failed to add pane to stack".to_string();
        let all_stacks = self.get_all_stacks()?;
        for stack in all_stacks {
            if let Some((id_of_flexible_pane_in_stack, _flexible_pane_in_stack)) =
                stack.iter().find(|(_p_id, p)| {
                    p.is_expanded_in_stack() && p.rows.as_usize() > MIN_TERMINAL_HEIGHT
                })
            {
                self.make_lowest_pane_in_stack_flexible(id_of_flexible_pane_in_stack)?;
                let all_stacked_pane_positions =
                    self.positions_in_stack(id_of_flexible_pane_in_stack)?;
                let position_of_flexible_pane =
                    self.position_of_flexible_pane(&all_stacked_pane_positions)?;
                let (flexible_pane_id, mut flexible_pane_geom) = *all_stacked_pane_positions
                    .get(position_of_flexible_pane)
                    .with_context(err_context)?;
                let mut position_for_new_pane = flexible_pane_geom;
                position_for_new_pane
                    .rows
                    .set_inner(position_for_new_pane.rows.as_usize() - 1);
                position_for_new_pane.y += 1;
                flexible_pane_geom.rows = Dimension::fixed(1);
                self.panes
                    .borrow_mut()
                    .get_mut(&flexible_pane_id)
                    .with_context(err_context)?
                    .set_geom(flexible_pane_geom);
                return Ok(position_for_new_pane);
            }
        }
        Err(anyhow!("Not enough room for another pane!"))
    }
    pub fn make_room_for_new_pane_in_stack(&mut self, pane_id: &PaneId) -> Result<PaneGeom> {
        let err_context = || "Failed to add pane to stack".to_string();

        let stack = self.positions_in_stack(pane_id).with_context(err_context)?;
        if let Some((id_of_flexible_pane_in_stack, _flexible_pane_in_stack)) = stack
            .iter()
            .find(|(_p_id, p)| p.is_expanded_in_stack() && p.rows.as_usize() > MIN_TERMINAL_HEIGHT)
        {
            self.make_lowest_pane_in_stack_flexible(id_of_flexible_pane_in_stack)?;
            let all_stacked_pane_positions =
                self.positions_in_stack(id_of_flexible_pane_in_stack)?;
            let position_of_flexible_pane =
                self.position_of_flexible_pane(&all_stacked_pane_positions)?;
            let (flexible_pane_id, mut flexible_pane_geom) = *all_stacked_pane_positions
                .get(position_of_flexible_pane)
                .with_context(err_context)?;
            let mut position_for_new_pane = flexible_pane_geom;
            position_for_new_pane
                .rows
                .set_inner(position_for_new_pane.rows.as_usize() - 1);
            position_for_new_pane.y += 1;
            flexible_pane_geom.rows = Dimension::fixed(1);
            self.panes
                .borrow_mut()
                .get_mut(&flexible_pane_id)
                .with_context(err_context)?
                .set_geom(flexible_pane_geom);
            return Ok(position_for_new_pane);
        }
        Err(anyhow!("Not enough room for another pane!"))
    }
    pub fn room_left_in_stack_of_pane_id(&self, pane_id: &PaneId) -> Option<usize> {
        // if the pane is stacked, returns the number of panes possible to add to this stack
        let Ok(stack) = self.positions_in_stack(pane_id) else {
            return None;
        };
        stack.iter().find_map(|(_p_id, p)| {
            if p.is_expanded_in_stack() {
                // this is the flexible pane
                Some(p.rows.as_usize().saturating_sub(MIN_TERMINAL_HEIGHT))
            } else {
                None
            }
        })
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
            geom: self
                .position_and_size_of_stack(pane_id)
                .with_context(|| format!("no stack around {pane_id:?}"))?,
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
    pub fn combine_vertically_aligned_panes_to_stack(
        &mut self,
        root_pane_id: &PaneId,
        neighboring_pane_ids: Vec<PaneId>,
    ) -> Result<()> {
        self.combine_to_stack(
            root_pane_id,
            &neighboring_pane_ids,
            SplitDirection::Vertical,
        )
    }
    pub fn combine_horizontally_aligned_panes_to_stack(
        &mut self,
        root_pane_id: &PaneId,
        neighboring_pane_ids: Vec<PaneId>,
    ) -> Result<()> {
        self.combine_to_stack(
            root_pane_id,
            &neighboring_pane_ids,
            SplitDirection::Horizontal,
        )
    }
    /// Make one stack of the root pane, the panes next to it along `direction`, and the panes both
    /// are stacked with. It takes the root's rectangle and, on the side of the neighbors, as much
    /// as one of them is deep, along the whole side of the root. The root is the open member.
    ///
    /// Nothing changes on an error.
    fn combine_to_stack(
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
        let geoms = stack_member_geoms(region, self.next_stack_id(), members.len(), open);
        let mut panes = self.panes.borrow_mut();
        for ((pane_id, old_geom), mut geom) in members.into_iter().zip(geoms) {
            geom.logical_position = old_geom.logical_position;
            if let Some(pane) = panes.get_mut(&pane_id) {
                pane.set_geom(geom);
            }
        }
        Ok(())
    }
    pub fn break_pane_out_of_stack(&mut self, pane_id: &PaneId) -> Option<Vec<PaneId>> {
        let err_context = || "Failed to break pane out of stack";
        let mut pane_ids_that_were_resized = vec![];
        let Some(position_and_size_of_stack) = self.position_and_size_of_stack(pane_id) else {
            log::error!("Could not find stack size for pane id: {:?}", pane_id);
            return None;
        };
        let mut all_stacked_pane_positions = self
            .positions_in_stack(pane_id)
            .with_context(err_context)
            .ok()?;
        if all_stacked_pane_positions.is_empty() {
            return None;
        }
        let flexible_pane_id_is_on_the_bottom = all_stacked_pane_positions
            .iter()
            .last()
            .map(|(_, last_pane_geom_in_stack)| last_pane_geom_in_stack.is_expanded_in_stack())
            .unwrap_or(false);
        let (
            mut new_position_and_size_of_stack,
            position_and_size_of_broken_out_pane,
            pane_id_to_break_out,
        ) = if flexible_pane_id_is_on_the_bottom {
            self.break_out_stack_geom_upwards(
                position_and_size_of_stack,
                &mut all_stacked_pane_positions,
            )?
        } else {
            self.break_out_stack_geom_downwards(
                position_and_size_of_stack,
                &mut all_stacked_pane_positions,
            )?
        };
        // Too small a stack to give the broken-out pane a row and keep one per remaining member:
        // leave it whole rather than lay out empty panes.
        if position_and_size_of_broken_out_pane.rows.as_usize() == 0
            || new_position_and_size_of_stack.rows.as_usize() < all_stacked_pane_positions.len()
        {
            return None;
        }
        let stack_id = all_stacked_pane_positions
            .first()
            .and_then(|(_, first_geom)| first_geom.stacked)?;
        let flexible_pane_id = self.get_flexible_pane_id(&all_stacked_pane_positions)?;
        self.set_geom_of_broken_out_pane(
            pane_id_to_break_out,
            position_and_size_of_broken_out_pane,
        );
        pane_ids_that_were_resized.push(pane_id_to_break_out);
        new_position_and_size_of_stack.stacked = Some(stack_id);
        self.reset_stack_size(
            &new_position_and_size_of_stack,
            &all_stacked_pane_positions,
            flexible_pane_id,
            &mut pane_ids_that_were_resized,
        );
        Some(pane_ids_that_were_resized)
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
    fn reset_stack_size(
        &self,
        new_position_and_size_of_stack: &PaneGeom,
        all_stacked_pane_positions: &[(PaneId, PaneGeom)],
        flexible_pane_id: PaneId,
        pane_ids_that_were_resized: &mut Vec<PaneId>,
    ) {
        let mut running_pane_geom = *new_position_and_size_of_stack;
        let only_one_pane_left_in_stack = all_stacked_pane_positions.len() == 1;
        let count_of_one_liners_in_stack =
            all_stacked_pane_positions.iter().len().saturating_sub(1);
        let flexible_pane_row_count = running_pane_geom
            .rows
            .as_usize()
            .saturating_sub(count_of_one_liners_in_stack);
        for (pane_id_in_stack, pane_geom_in_stack) in all_stacked_pane_positions.iter() {
            let logical_position = pane_geom_in_stack.logical_position;
            if only_one_pane_left_in_stack {
                self.set_geom_of_broken_out_pane(*pane_id_in_stack, running_pane_geom);
            } else if pane_id_in_stack == &flexible_pane_id {
                self.set_geom_of_flexible_pane(
                    *pane_id_in_stack,
                    &mut running_pane_geom,
                    flexible_pane_row_count,
                    logical_position,
                );
            } else {
                self.set_geom_of_one_liner_pane(
                    *pane_id_in_stack,
                    &mut running_pane_geom,
                    logical_position,
                );
            }
            pane_ids_that_were_resized.push(*pane_id_in_stack);
        }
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
    fn set_geom_of_flexible_pane(
        &self,
        pane_id_of_flexible_pane: PaneId,
        running_pane_geom: &mut PaneGeom,
        row_count: usize,
        logical_position: Option<usize>,
    ) {
        let mut flexible_pane_geom = *running_pane_geom;
        let mut panes = self.panes.borrow_mut();
        if let Some(pane_in_stack) = panes.get_mut(&pane_id_of_flexible_pane) {
            flexible_pane_geom.rows.set_inner(row_count);
            running_pane_geom.y += flexible_pane_geom.rows.as_usize();
            running_pane_geom
                .rows
                .decrease_inner(flexible_pane_geom.rows.as_usize());
            flexible_pane_geom.logical_position = logical_position;
            pane_in_stack.set_geom(flexible_pane_geom);
        }
    }
    fn set_geom_of_one_liner_pane(
        &self,
        pane_id_of_one_liner_pane: PaneId,
        running_pane_geom: &mut PaneGeom,
        logical_position: Option<usize>,
    ) {
        let mut one_liner_geom = *running_pane_geom;
        let mut panes = self.panes.borrow_mut();
        if let Some(pane_in_stack) = panes.get_mut(&pane_id_of_one_liner_pane) {
            one_liner_geom.rows = Dimension::fixed(1);
            running_pane_geom.y += 1;
            running_pane_geom.rows.decrease_inner(1);
            one_liner_geom.logical_position = logical_position;
            pane_in_stack.set_geom(one_liner_geom);
        }
    }
    fn break_out_stack_geom_upwards(
        &self,
        position_and_size_of_stack: PaneGeom,
        all_stacked_pane_positions: &mut Vec<(PaneId, PaneGeom)>,
    ) -> Option<(PaneGeom, PaneGeom, PaneId)> {
        let mut new_position_and_size_of_stack = position_and_size_of_stack;
        let rows_for_broken_out_pane = new_position_and_size_of_stack
            .rows
            .split_out(all_stacked_pane_positions.len() as f64);
        let mut position_and_size_of_broken_out_pane = position_and_size_of_stack;
        position_and_size_of_broken_out_pane.stacked = None;
        position_and_size_of_broken_out_pane.rows = rows_for_broken_out_pane;
        new_position_and_size_of_stack.y = position_and_size_of_broken_out_pane.y
            + position_and_size_of_broken_out_pane.rows.as_usize();
        let pane_id_to_break_out = all_stacked_pane_positions.remove(0).0;
        Some((
            new_position_and_size_of_stack,
            position_and_size_of_broken_out_pane,
            pane_id_to_break_out,
        ))
    }
    fn break_out_stack_geom_downwards(
        &self,
        position_and_size_of_stack: PaneGeom,
        all_stacked_pane_positions: &mut Vec<(PaneId, PaneGeom)>,
    ) -> Option<(PaneGeom, PaneGeom, PaneId)> {
        let mut new_position_and_size_of_stack = position_and_size_of_stack;
        let rows_for_broken_out_pane = new_position_and_size_of_stack
            .rows
            .split_out(all_stacked_pane_positions.len() as f64);
        let mut position_and_size_of_broken_out_pane = position_and_size_of_stack;
        position_and_size_of_broken_out_pane.stacked = None;
        position_and_size_of_broken_out_pane.y =
            new_position_and_size_of_stack.y + new_position_and_size_of_stack.rows.as_usize();
        position_and_size_of_broken_out_pane.rows = rows_for_broken_out_pane;
        let pane_id_to_break_out = all_stacked_pane_positions.pop()?.0;
        Some((
            new_position_and_size_of_stack,
            position_and_size_of_broken_out_pane,
            pane_id_to_break_out,
        ))
    }
    fn get_flexible_pane_id(
        &self,
        all_stacked_pane_positions: &[(PaneId, PaneGeom)],
    ) -> Option<PaneId> {
        let err_context = || "Failed to get flexible pane id";
        let position_of_flexible_pane = self
            .position_of_flexible_pane(all_stacked_pane_positions)
            .with_context(err_context)
            .ok()?;
        let (flexible_pane_id, _flexible_pane_geom) = all_stacked_pane_positions
            .get(position_of_flexible_pane)
            .copied()
            .with_context(err_context)
            .ok()?;
        Some(flexible_pane_id)
    }
    fn get_all_stacks(&self) -> Result<Vec<Vec<(PaneId, PaneGeom)>>> {
        let err_context = || "Failed to get positions in stack";
        let panes = self.panes.borrow();
        let all_flexible_panes_in_stack: Vec<PaneId> = panes
            .iter()
            .filter(|(_pid, p)| p.position_and_size().is_expanded_in_stack())
            .map(|(pid, _p)| *pid)
            .collect();
        let mut stacks = vec![];
        for pane_id in all_flexible_panes_in_stack {
            stacks.push(
                self.positions_in_stack(&pane_id)
                    .with_context(err_context)?,
            );
        }
        Ok(stacks)
    }
    fn fill_space_over_one_liner_pane(&mut self, id: &PaneId) -> Result<bool> {
        let (position_of_current_pane, position_of_flexible_pane) =
            self.position_of_current_and_flexible_pane(id)?;
        if position_of_current_pane > position_of_flexible_pane {
            self.fill_space_over_one_liner_pane_above_flexible_pane(id)
        } else {
            self.fill_space_over_one_liner_pane_below_flexible_pane(id)
        }
    }
    fn fill_space_over_visible_stacked_pane(&mut self, id: &PaneId) -> Result<bool> {
        let err_context = || "Failed to fill_space_over_visible_stacked_pane".to_string();
        let all_stacked_pane_positions = self.positions_in_stack(id)?;
        let mut panes = self.panes.borrow_mut();
        let pane_to_close = panes.get(id).with_context(err_context)?;
        let position_of_current_pane =
            self.position_of_current_pane(&all_stacked_pane_positions, pane_to_close)?;
        let only_one_pane_remaining_in_stack_after_close = all_stacked_pane_positions.len() == 2;
        if all_stacked_pane_positions.len() > position_of_current_pane + 1 {
            let mut pane_to_close_position_and_size = pane_to_close.position_and_size();
            pane_to_close_position_and_size
                .rows
                .set_inner(pane_to_close_position_and_size.rows.as_usize() + 1);
            let pane_id_below = all_stacked_pane_positions
                .get(position_of_current_pane + 1)
                .map(|(pid, _)| *pid)
                .with_context(err_context)?;
            if only_one_pane_remaining_in_stack_after_close {
                pane_to_close_position_and_size.stacked = None;
            }
            let pane_below = panes.get_mut(&pane_id_below).with_context(err_context)?;
            pane_to_close_position_and_size.logical_position =
                pane_below.position_and_size().logical_position;
            pane_below.set_geom(pane_to_close_position_and_size);
            Ok(true)
        } else if position_of_current_pane > 0 {
            let mut pane_to_close_position_and_size = pane_to_close.position_and_size();
            pane_to_close_position_and_size
                .rows
                .set_inner(pane_to_close_position_and_size.rows.as_usize() + 1);
            pane_to_close_position_and_size.y -= 1;
            let pane_id_above = all_stacked_pane_positions
                .get(position_of_current_pane - 1)
                .map(|(pid, _)| *pid)
                .with_context(err_context)?;
            if only_one_pane_remaining_in_stack_after_close {
                pane_to_close_position_and_size.stacked = None;
            }
            let pane_above = panes.get_mut(&pane_id_above).with_context(err_context)?;
            pane_to_close_position_and_size.logical_position =
                pane_above.position_and_size().logical_position;
            pane_above.set_geom(pane_to_close_position_and_size);
            Ok(true)
        } else {
            Ok(false)
        }
    }
    fn fill_space_over_one_liner_pane_above_flexible_pane(&mut self, id: &PaneId) -> Result<bool> {
        let err_context =
            || "Failed to fill_space_over_one_liner_pane_above_flexible_pane".to_string();
        let all_stacked_pane_positions = self.positions_in_stack(id)?;
        let mut panes = self.panes.borrow_mut();
        let pane_to_close = panes.get(id).with_context(err_context)?;
        let position_of_current_pane =
            self.position_of_current_pane(&all_stacked_pane_positions, pane_to_close)?;
        let position_of_flexible_pane =
            self.position_of_flexible_pane(&all_stacked_pane_positions)?;
        let id_of_flexible_pane = all_stacked_pane_positions
            .get(position_of_flexible_pane)
            .map(|(pid, _p)| *pid)
            .with_context(err_context)?;
        let flexible_pane = panes
            .get_mut(&id_of_flexible_pane)
            .with_context(err_context)?;
        let mut flexible_pane_position_and_size = flexible_pane.position_and_size();
        flexible_pane_position_and_size
            .rows
            .set_inner(flexible_pane_position_and_size.rows.as_usize() + 1);
        flexible_pane.set_geom(flexible_pane_position_and_size);
        for (i, (pid, _position)) in all_stacked_pane_positions.iter().enumerate() {
            if i > position_of_flexible_pane && i < position_of_current_pane {
                let pane = panes.get_mut(pid).with_context(err_context)?;
                let mut pane_position_and_size = pane.position_and_size();
                pane_position_and_size.y += 1;
                pane.set_geom(pane_position_and_size);
            }
        }
        Ok(true)
    }
    fn fill_space_over_one_liner_pane_below_flexible_pane(&mut self, id: &PaneId) -> Result<bool> {
        let err_context =
            || "Failed to fill_space_over_one_liner_pane_below_flexible_pane".to_string();
        let all_stacked_pane_positions = self.positions_in_stack(id)?;
        let mut panes = self.panes.borrow_mut();
        let pane_to_close = panes.get(id).with_context(err_context)?;
        let position_of_current_pane =
            self.position_of_current_pane(&all_stacked_pane_positions, pane_to_close)?;
        let position_of_flexible_pane =
            self.position_of_flexible_pane(&all_stacked_pane_positions)?;
        let id_of_flexible_pane = all_stacked_pane_positions
            .get(position_of_flexible_pane)
            .map(|(pid, _p)| *pid)
            .with_context(err_context)?;
        let flexible_pane = panes
            .get_mut(&id_of_flexible_pane)
            .with_context(err_context)?;
        let mut flexible_pane_position_and_size = flexible_pane.position_and_size();
        flexible_pane_position_and_size
            .rows
            .set_inner(flexible_pane_position_and_size.rows.as_usize() + 1);
        flexible_pane.set_geom(flexible_pane_position_and_size);
        for (i, (pid, _position)) in all_stacked_pane_positions.iter().enumerate() {
            if i > position_of_current_pane && i <= position_of_flexible_pane {
                let pane = panes.get_mut(pid).with_context(err_context)?;
                let mut pane_position_and_size = pane.position_and_size();
                pane_position_and_size.y = pane_position_and_size.y.saturating_sub(1);
                pane.set_geom(pane_position_and_size);
            }
        }
        Ok(true)
    }
    fn make_lowest_pane_in_stack_flexible(&mut self, destination_pane_id: &PaneId) -> Result<()> {
        let err_context = || "Failed to make_lowest_pane_flexible".to_string();
        let mut all_stacked_pane_positions = self.positions_in_stack(destination_pane_id)?;
        let position_of_flexible_pane =
            self.position_of_flexible_pane(&all_stacked_pane_positions)?;
        if position_of_flexible_pane != all_stacked_pane_positions.len().saturating_sub(1) {
            let mut panes = self.panes.borrow_mut();
            let height_of_flexible_pane = all_stacked_pane_positions
                .get(position_of_flexible_pane)
                .map(|(_pid, p)| p.rows)
                .with_context(err_context)?;
            let &mut (ref mut lowest_pane_id, mut lowest_pane_geom) = all_stacked_pane_positions
                .last_mut()
                .with_context(err_context)?;
            lowest_pane_geom.rows = height_of_flexible_pane;
            panes
                .get_mut(lowest_pane_id)
                .with_context(err_context)?
                .set_geom(lowest_pane_geom);
            let &(ref flexible_pane_id, mut flexible_pane_geom) = all_stacked_pane_positions
                .get(position_of_flexible_pane)
                .with_context(err_context)?;
            flexible_pane_geom.rows = Dimension::fixed(1);
            panes
                .get_mut(flexible_pane_id)
                .with_context(err_context)?
                .set_geom(flexible_pane_geom);
            for (i, (pid, _position)) in all_stacked_pane_positions.iter().enumerate() {
                if i > position_of_flexible_pane {
                    let pane = panes.get_mut(pid).with_context(err_context)?;
                    let mut pane_position_and_size = pane.position_and_size();
                    pane_position_and_size.y = pane_position_and_size
                        .y
                        .saturating_sub(height_of_flexible_pane.as_usize() - 1);
                    pane.set_geom(pane_position_and_size);
                }
            }
        }
        Ok(())
    }
    fn make_highest_pane_in_stack_flexible(&mut self, destination_pane_id: &PaneId) -> Result<()> {
        let err_context = || "Failed to make_lowest_pane_flexible".to_string();
        let mut all_stacked_pane_positions = self.positions_in_stack(destination_pane_id)?;
        let position_of_flexible_pane =
            self.position_of_flexible_pane(&all_stacked_pane_positions)?;
        if position_of_flexible_pane != 0 {
            let mut panes = self.panes.borrow_mut();
            let height_of_flexible_pane = all_stacked_pane_positions
                .get(position_of_flexible_pane)
                .map(|(_pid, p)| p.rows)
                .with_context(err_context)?;
            let &mut (ref mut highest_pane_id, mut highest_pane_geom) = all_stacked_pane_positions
                .first_mut()
                .with_context(err_context)?;
            let y_of_whole_stack = highest_pane_geom.y;
            highest_pane_geom.rows = height_of_flexible_pane;
            panes
                .get_mut(highest_pane_id)
                .with_context(err_context)?
                .set_geom(highest_pane_geom);
            let &(ref flexible_pane_id, mut flexible_pane_geom) = all_stacked_pane_positions
                .get(position_of_flexible_pane)
                .with_context(err_context)?;
            flexible_pane_geom.rows = Dimension::fixed(1);
            panes
                .get_mut(flexible_pane_id)
                .with_context(err_context)?
                .set_geom(flexible_pane_geom);
            for (i, (pid, _position)) in all_stacked_pane_positions.iter().enumerate() {
                if i > 0 {
                    let pane = panes.get_mut(pid).with_context(err_context)?;
                    let mut pane_position_and_size = pane.position_and_size();
                    pane_position_and_size.y =
                        y_of_whole_stack + height_of_flexible_pane.as_usize() + (i - 1);
                    pane.set_geom(pane_position_and_size);
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "./unit/stacked_panes_tests.rs"]
mod stacked_panes_tests;
