use super::is_inside_viewport;
use super::pane_resizer::{self, PaneResizer, Span};
use super::stacked_panes::{PaneUnit, StackedPanes};
use crate::pane::{MIN_TERMINAL_HEIGHT, MIN_TERMINAL_WIDTH};
use crate::{pane::TiledGridPane, panes::PaneId};
use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use yinz_runtime::errors::prelude::*;
use yinz_types::geometry::{Direction, Resize, ResizeStrategy};
use yinz_types::{
    geometry::SplitDirection,
    pane_size::{Dimension, PaneGeom, Size, Viewport},
};

use std::ops::Range;

pub const RESIZE_PERCENT: f64 = 5.0;
const DEFAULT_CURSOR_HEIGHT_WIDTH_RATIO: usize = 4;

/// Panes that share a resize border. The aligned panes move with the target,
/// those across the border give up or receive the space.
struct ResizeNeighbors {
    before: Vec<PaneId>,
    after: Vec<PaneId>,
    opposite: Vec<PaneId>,
}

// For error reporting
fn no_pane_id(pane_id: &PaneId) -> String {
    format!("no tiled pane with ID {:?} found", pane_id)
}

fn space_along(area: Size, direction: SplitDirection) -> usize {
    match direction {
        SplitDirection::Horizontal => area.cols,
        SplitDirection::Vertical => area.rows,
    }
}

fn size_along(geom: &PaneGeom, direction: SplitDirection) -> Dimension {
    match direction {
        SplitDirection::Horizontal => geom.cols,
        SplitDirection::Vertical => geom.rows,
    }
}

/// The rows a pane crosses if `direction` is horizontal, and otherwise the columns.
fn lines_across(geom: &PaneGeom, direction: SplitDirection) -> Range<usize> {
    match direction {
        SplitDirection::Horizontal => geom.y..geom.y + geom.rows.as_usize(),
        SplitDirection::Vertical => geom.x..geom.x + geom.cols.as_usize(),
    }
}

fn edge(geom: &PaneGeom, direction: Direction) -> usize {
    match direction {
        Direction::Up => geom.y,
        Direction::Down => geom.y + geom.rows.as_usize(),
        Direction::Left => geom.x,
        Direction::Right => geom.x + geom.cols.as_usize(),
    }
}

/// Whether the units fill a side of the root from end to end, without a gap or an overlap, and all
/// touch it.
fn units_line_side(root: &PaneGeom, units: &[PaneUnit], direction: Direction) -> bool {
    let along = SplitDirection::from(direction);
    let touches = |unit: &PaneGeom| edge(unit, direction.invert()) == edge(root, direction);
    let mut lines: Vec<Range<usize>> = units
        .iter()
        .map(|unit| lines_across(&unit.geom, along))
        .collect();
    lines.sort_by_key(|lines| lines.start);
    let side = lines_across(root, along);
    let mut end = side.start;
    for lines in &lines {
        if lines.start != end {
            return false;
        }
        end = lines.end;
    }
    end == side.end && units.iter().all(|unit| touches(&unit.geom))
}

/// The sizes some panes ask for along one direction. A stack goes by the id of its expanded pane,
/// like in the resizer.
type RequestedSizes = HashMap<PaneId, Dimension>;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Navigation {
    Focus,
    /// Move from a specified pane without changing a vertical stack.
    FocusAdjacent,
    /// Swaps use layout coordinates, even when the content is centered.
    MovePane,
}

pub struct TiledPaneGrid<'a, G: TiledGridPane + ?Sized> {
    panes: super::PaneRefs<'a, G>,
    display_area: Size, // Includes the tab and status bars. Only the inner viewport has an offset.
    viewport: Viewport, // includes all non-UI panes
}

impl<'a, G: TiledGridPane + ?Sized> TiledPaneGrid<'a, G> {
    pub fn new(
        panes: impl IntoIterator<Item = (&'a PaneId, &'a mut Box<G>)>,
        panes_to_hide: &HashSet<PaneId>,
        display_area: Viewport,
        viewport: Viewport,
    ) -> Self {
        TiledPaneGrid {
            panes: super::visible_pane_refs(panes, panes_to_hide),
            display_area: Size {
                cols: display_area.cols,
                rows: display_area.rows,
            },
            viewport,
        }
    }

    /// A split divides a rectangle in the current grid. A terminal too
    /// small for the grid may be showing only part of that rectangle.
    pub(super) fn layout_after_split(&mut self, direction: SplitDirection) -> Result<()> {
        self.layout(direction, space_along(self.occupied_area(), direction))
    }

    pub fn layout(&mut self, direction: SplitDirection, space: usize) -> Result<()> {
        let mut pane_resizer = PaneResizer::new(self.panes.clone());
        if super::only_bars(self.panes.borrow().values().map(|pane| &**pane)) {
            // No pane takes the area between them, until a content pane is placed there.
            pane_resizer.keep_gaps(space_along(self.display_area, direction));
        }
        pane_resizer.layout(direction, space)
    }
    pub fn get_pane_geom(&self, pane_id: &PaneId) -> Option<PaneGeom> {
        self.geom_and_min_height(pane_id).map(|(geom, _)| geom)
    }

    fn geom_and_min_height(&self, pane_id: &PaneId) -> Option<(PaneGeom, usize)> {
        let pane = self.panes.borrow().get(pane_id)?.current_geom();
        if !pane.is_stacked() {
            return Some((pane, MIN_TERMINAL_HEIGHT));
        }
        let (mut bounds, members) =
            StackedPanes::new(self.panes.clone()).stack_geometry(pane_id)?;
        bounds.stacked = pane.stacked;
        Some((bounds, members))
    }

    fn pane_is_flexible(&self, direction: SplitDirection, pane_id: &PaneId) -> Result<bool> {
        let err_context =
            || format!("failed to determine if pane {pane_id:?} is flexible in {direction:?}");

        let pane_geom = self
            .get_pane_geom(pane_id)
            .with_context(|| no_pane_id(pane_id))
            .with_context(err_context)?;
        Ok(!size_along(&pane_geom, direction).is_fixed())
    }

    fn resize_neighbors(&self, pane_id: &PaneId, direction: Direction) -> Result<ResizeNeighbors> {
        let mut opposite = self.pane_ids_directly_next_to(pane_id, &direction)?;
        let (start, end) = if direction.is_horizontal() {
            (Direction::Up, Direction::Down)
        } else {
            (Direction::Left, Direction::Right)
        };
        let borders = opposite
            .iter()
            .filter_map(|id| self.get_pane_geom(id).map(|geom| edge(&geom, start)))
            .collect();
        let (from, before) =
            self.contiguous_panes_with_alignment(pane_id, &borders, direction, start)?;
        let (to, after) =
            self.contiguous_panes_with_alignment(pane_id, &borders, direction, end)?;
        opposite.retain(|id| self.pane_is_between_borders(id, direction.into(), from..to));
        Ok(ResizeNeighbors {
            before,
            after,
            opposite,
        })
    }

    /// Find the whole moving border once, including the panes on the far side
    /// whose minimum size and fixed constraints can block the resize.
    fn resizable_neighbors(
        &self,
        pane_id: &PaneId,
        direction: Direction,
        resize: Resize,
        change_by: (f64, f64),
    ) -> Result<Option<ResizeNeighbors>> {
        let err_context = || {
            let strategy = ResizeStrategy::new(resize, Some(direction));
            format!("failed to determine if pane {pane_id:?} can {strategy}")
        };
        let along = direction.into();
        if !self
            .pane_is_flexible(along, pane_id)
            .with_context(err_context)?
        {
            let pane_ids = vec![*pane_id];
            return Err(YinzError::CantResizeFixedPanes { pane_ids }).with_context(err_context);
        }
        let neighbors = self
            .resize_neighbors(pane_id, direction)
            .context("Failed to get neighboring panes")
            .with_context(err_context)?;
        if neighbors.opposite.is_empty() {
            return Ok(None);
        }
        let pane_ids: Vec<_> = neighbors
            .opposite
            .iter()
            .filter(|p| !self.pane_is_flexible(along, p).unwrap_or(false))
            .copied()
            .collect();
        if !pane_ids.is_empty() {
            return Err(YinzError::CantResizeFixedPanes { pane_ids }).with_context(err_context);
        }

        let shrinking = match resize {
            Resize::Increase => neighbors.opposite.as_slice(),
            Resize::Decrease => std::slice::from_ref(pane_id),
        };
        let by = if direction.is_horizontal() {
            change_by.0
        } else {
            change_by.1
        };
        for id in shrinking {
            if !self
                .can_reduce_pane(id, along, by)
                .with_context(err_context)?
            {
                return Ok(None);
            }
        }
        Ok(Some(neighbors))
    }

    fn resize_border(
        &mut self,
        pane_id: &PaneId,
        strategy: ResizeStrategy,
        change_by: (f64, f64),
        neighbors: ResizeNeighbors,
    ) -> Result<bool> {
        let resizing: Vec<_> = std::iter::once(*pane_id)
            .chain(neighbors.before)
            .chain(neighbors.after)
            .collect();
        let opposite = &neighbors.opposite;
        if strategy.direction_horizontal() {
            self.resize_horizontal(pane_id, &strategy, change_by.0, &resizing, opposite)
        } else {
            self.resize_vertical(&strategy, change_by.1, &resizing, opposite)
        }
    }

    /// Resize a tiled pane. Returns whether the pane changed size.
    pub fn change_pane_size(
        &mut self,
        pane_id: &PaneId,
        strategy: &ResizeStrategy,
        change_by: (f64, f64),
    ) -> Result<bool> {
        use Direction as Dir;
        let error_for = |strategy: ResizeStrategy| {
            format!("failed to {strategy} by {change_by:?} for pane {pane_id:?}")
        };
        let err_context = || error_for(*strategy);
        let mut fixed_panes_blocking_resize = vec![];

        if let Some(direction) = strategy.direction {
            let mut check = |direction, resize| match self
                .resizable_neighbors(pane_id, direction, resize, change_by)
            {
                Err(err) => match err.downcast_ref::<YinzError>() {
                    Some(YinzError::CantResizeFixedPanes { pane_ids }) => {
                        fixed_panes_blocking_resize.extend_from_slice(pane_ids);
                        Ok(None)
                    },
                    _ => Err(err),
                },
                ok => ok,
            };

            // At a boundary, growing in one direction can shrink the opposite
            // side instead. Check both so a blocked resize reports all fixed panes.
            let primary = check(direction, strategy.resize)?;
            let inverted = if strategy.resize_increase() && strategy.invert_on_boundaries {
                check(direction.invert(), strategy.resize.invert())?
            } else {
                None
            };
            let (strategy, neighbors) = match (primary, inverted) {
                (Some(neighbors), _) => (*strategy, neighbors),
                (None, Some(neighbors)) => (strategy.invert(), neighbors),
                (None, None) => {
                    return Err(YinzError::CantResizeFixedPanes {
                        pane_ids: fixed_panes_blocking_resize,
                    })
                    .with_context(err_context);
                },
            };
            self.resize_border(pane_id, strategy, change_by, neighbors)
                .with_context(err_context)
        } else {
            // A compound resize may need to adjust the pane touching the same corner.
            let active = self
                .get_pane_geom(pane_id)
                .with_context(|| no_pane_id(pane_id))
                .with_context(err_context)?;
            let corners = |direction| -> Result<_> {
                let (mut left, mut right) = (None, None);
                let ids = self
                    .pane_ids_directly_next_to(pane_id, &direction)
                    .unwrap_or_default();
                for id in ids.into_iter().filter(|id| self.is_inside_viewport(id)) {
                    let pane = self
                        .get_pane_geom(&id)
                        .with_context(|| no_pane_id(&id))
                        .with_context(err_context)?;
                    if edge(&active, Dir::Right) == pane.x {
                        right = Some(id);
                    } else if active.x == edge(&pane, Dir::Right) {
                        left = Some(id);
                    }
                }
                Ok((left, right))
            };
            let (below_left, below_right) = corners(Dir::Down)?;
            let (above_left, above_right) = corners(Dir::Up)?;
            let directional = |direction| ResizeStrategy {
                direction: Some(direction),
                invert_on_boundaries: false,
                ..*strategy
            };

            // Try compound resizes first. Their vertical move may require a
            // compensating resize on the opposite edge of the corner pane.
            let mut rounding_error = None;
            for (main_dir, sub_dir, aligned) in [
                (Dir::Right, Dir::Down, below_right),
                (Dir::Left, Dir::Down, below_left),
                (Dir::Right, Dir::Up, above_right),
                (Dir::Left, Dir::Up, above_left),
            ] {
                let Ok(Some(neighbors)) =
                    self.resizable_neighbors(pane_id, main_dir, strategy.resize, change_by)
                else {
                    continue;
                };
                let Ok(Some(_)) =
                    self.resizable_neighbors(pane_id, sub_dir, strategy.resize, change_by)
                else {
                    continue;
                };
                let main_strategy = directional(main_dir);
                match self
                    .resize_border(pane_id, main_strategy, change_by, neighbors)
                    .with_context(|| error_for(main_strategy))
                {
                    Ok(true) => {},
                    Ok(false) => continue,
                    Err(err) => match err.downcast_ref::<YinzError>() {
                        Some(YinzError::PaneSizeUnchanged) => {
                            rounding_error.get_or_insert(err);
                            continue;
                        },
                        _ => return Err(err).with_context(err_context),
                    },
                }
                // The first move can change which panes share the second border.
                if self
                    .change_pane_size(pane_id, &directional(sub_dir), change_by)
                    .with_context(err_context)?
                    && let Some(aligned_pane) = aligned
                {
                    match self.change_pane_size(
                        &aligned_pane,
                        &ResizeStrategy {
                            resize: strategy.resize.invert(),
                            ..directional(main_dir.invert())
                        },
                        change_by,
                    ) {
                        Ok(_) => {},
                        Err(err) => match err.downcast_ref::<YinzError>() {
                            Some(YinzError::PaneSizeUnchanged) => {},
                            _ => return Err(err).with_context(err_context),
                        },
                    }
                }
                // The main resize succeeded even if subsequent adjustments were blocked.
                return Ok(true);
            }

            // Only the single-direction attempts contribute fixed-pane blockers.
            for main_dir in [Dir::Right, Dir::Down, Dir::Left, Dir::Up] {
                match self.change_pane_size(pane_id, &directional(main_dir), change_by) {
                    Ok(true) => return Ok(true),
                    Ok(false) => {},
                    Err(err) => match err.downcast_ref::<YinzError>() {
                        Some(YinzError::CantResizeFixedPanes { pane_ids }) => {
                            fixed_panes_blocking_resize.extend_from_slice(pane_ids);
                        },
                        Some(YinzError::PaneSizeUnchanged) => {
                            rounding_error.get_or_insert(err);
                        },
                        _ => return Err(err).with_context(err_context),
                    },
                }
            }
            // A larger retry can succeed even when other directions have fixed-pane blockers.
            if let Some(err) = rounding_error {
                return Err(err).with_context(err_context);
            }
            if !fixed_panes_blocking_resize.is_empty() {
                fixed_panes_blocking_resize.sort_unstable();
                fixed_panes_blocking_resize.dedup();
                return Err(YinzError::CantResizeFixedPanes {
                    pane_ids: fixed_panes_blocking_resize,
                })
                .with_context(err_context);
            }
            Ok(false)
        }
    }

    /// Move the entire shared border or leave it in place. An aligned pane may be
    /// shorter than the focused pane. Changing just the other percentages leaves
    /// contradictory requests that can break the next split or terminal resize.
    fn resize_vertical(
        &mut self,
        strategy: &ResizeStrategy,
        change_by: f64,
        resizing: &[PaneId],
        neighbors: &[PaneId],
    ) -> Result<bool> {
        let (growing, shrinking) = match strategy.resize {
            Resize::Increase => (resizing, neighbors),
            Resize::Decrease => (neighbors, resizing),
        };
        let stacks = StackedPanes::new(self.panes.clone());
        let mut sizes = RequestedSizes::new();
        for (ids, delta) in [(shrinking, -change_by), (growing, change_by)] {
            for id in ids {
                if delta < 0.0 && !self.can_reduce_pane(id, SplitDirection::Vertical, change_by)? {
                    return Ok(false);
                }
                let geom = self.get_pane_geom(id).with_context(|| no_pane_id(id))?;
                let Some(percent) = geom.rows.as_percent() else {
                    return Ok(false);
                };
                let member = if geom.is_stacked() {
                    stacks
                        .flexible_pane_id_in_stack(id)
                        .with_context(|| no_pane_id(id))?
                } else {
                    *id
                };
                sizes.insert(member, Dimension::percent(percent + delta));
            }
        }
        let mut resizer = PaneResizer::new(self.panes.clone());
        let spans = resizer.preview(
            SplitDirection::Vertical,
            self.display_area.rows,
            |id, size| {
                if let Some(requested) = sizes.get(&id) {
                    *size = *requested;
                }
            },
        )?;
        resizer.apply_spans(spans)?;
        Ok(true)
    }

    fn resize_horizontal(
        &mut self,
        pane_id: &PaneId,
        strategy: &ResizeStrategy,
        change_by: f64,
        resizing: &[PaneId],
        neighbors: &[PaneId],
    ) -> Result<bool> {
        let sign = if strategy.resize_increase() {
            1.0
        } else {
            -1.0
        };
        let stacks = StackedPanes::new(self.panes.clone());
        let mut changes = HashMap::new();
        let mut maximum: f64 = 100.0;
        let mut maximum_percent: f64 = 100.0;
        for (ids, sign) in [(resizing, sign), (neighbors, -sign)] {
            for id in ids {
                let geom = self.get_pane_geom(id).with_context(|| no_pane_id(id))?;
                let Some(percent) = geom.cols.as_percent() else {
                    return Err(YinzError::CantResizeFixedPanes {
                        pane_ids: vec![*id],
                    }
                    .into());
                };
                if sign < 0.0 {
                    maximum_percent = maximum_percent.min(percent - RESIZE_PERCENT);
                    maximum = maximum.min(maximum_percent).min(
                        geom.cols.as_usize().saturating_sub(MIN_TERMINAL_WIDTH) as f64 * 100.0
                            / self.display_area.cols as f64,
                    );
                }
                let id = if geom.is_stacked() {
                    stacks
                        .flexible_pane_id_in_stack(id)
                        .with_context(|| no_pane_id(id))?
                } else {
                    *id
                };
                changes.insert(id, sign);
            }
        }
        let panes = self.panes.borrow();
        let pane = panes.get(pane_id).with_context(|| no_pane_id(pane_id))?;
        let packed = pane.render_width().is_some();
        let capped = pane.max_content_width() > 0;
        let current = pane.render_geom().cols.as_usize();
        let offset = pane.get_content_offset();
        let frame = offset.left + offset.right;
        let outer_limit = if capped {
            pane.max_content_width().saturating_add(frame)
        } else {
            usize::MAX
        };
        let movement = (change_by * self.viewport.cols as f64 / 100.0 + 1e-9).floor() as usize;
        let content = current.saturating_sub(frame);
        let desired = if strategy.resize_increase() {
            content.saturating_add(movement)
        } else {
            content.saturating_sub(movement)
        }
        .saturating_add(frame);
        let mut input = Vec::new();
        let mut ui = Vec::new();
        for pane in panes.values() {
            if super::is_ui_pane(&**pane) {
                ui.push(pane.current_geom());
            } else {
                input.push(pane_resizer::agent_width_input(&**pane));
            }
        }
        drop(panes);
        input.sort_by_key(|(id, _, _, _)| *id);
        if (packed || capped) && desired == current {
            return Err(YinzError::PaneSizeUnchanged.into());
        }
        let mut resizer = PaneResizer::new(self.panes.clone());
        let mut preview = |amount: f64| -> Result<_> {
            let spans = resizer.preview(
                SplitDirection::Horizontal,
                self.display_area.cols,
                |id, size| {
                    if let (Some(percent), Some(sign)) = (size.as_percent(), changes.get(&id)) {
                        size.set_percent(percent + sign * amount);
                    }
                },
            )?;
            for span in &spans {
                if span.size.is_percent()
                    && span.size.as_usize() < MIN_TERMINAL_WIDTH
                    && let Some(id) = span.pid
                    && span.size.as_usize()
                        < self
                            .get_pane_geom(&id)
                            .with_context(|| no_pane_id(&id))?
                            .cols
                            .as_usize()
                {
                    return Ok(None);
                }
            }
            let by_id: HashMap<_, _> = spans
                .iter()
                .filter_map(|span| Some((span.pid?, span)))
                .collect();
            let mut candidate = input.clone();
            for (id, geom, _, _) in &mut candidate {
                let main = if geom.is_stacked() {
                    stacks
                        .flexible_pane_id_in_stack(id)
                        .with_context(|| no_pane_id(id))?
                } else {
                    *id
                };
                if let Some(span) = by_id.get(&main) {
                    geom.x = span.pos;
                    geom.cols = span.size;
                }
            }
            let widths = pane_resizer::agent_widths(&candidate, &ui)?;
            if packed && widths.is_empty() {
                return Ok(None);
            }
            let main = self
                .get_pane_geom(pane_id)
                .filter(|geom| geom.is_stacked())
                .and_then(|_| stacks.flexible_pane_id_in_stack(pane_id))
                .unwrap_or(*pane_id);
            let width = widths
                .get(pane_id)
                .map(|(_, width)| *width)
                .or_else(|| by_id.get(&main).map(|span| span.size.as_usize()))
                .with_context(|| no_pane_id(pane_id))?;
            Ok(Some((spans, width.min(outer_limit))))
        };
        let chosen = if packed || capped {
            let mut best = None;
            let mut best_width = current;
            let mut best_amount = maximum;
            let mut target = desired;
            for _ in 0..2 {
                let mut low = 0.0;
                let mut high = best_amount;
                let mut amount = high;
                loop {
                    let candidate = preview(amount)?;
                    if let Some((spans, width)) = candidate {
                        let movement = (width as f64 - current as f64) * sign;
                        let requested = (desired as f64 - current as f64) * sign;
                        if movement > 0.0
                            && movement <= requested
                            && (width.abs_diff(desired) < best_width.abs_diff(desired)
                                || (width == best_width && amount < best_amount))
                        {
                            best = Some(spans);
                            best_width = width;
                            best_amount = amount;
                        }
                        if (width as f64 - target as f64) * sign >= 0.0 {
                            high = amount;
                        } else {
                            low = amount;
                        }
                    } else {
                        high = amount;
                    }
                    if (high - low) * self.display_area.cols as f64 / 100.0 < 0.25 {
                        break;
                    }
                    amount = (low + high) / 2.0;
                }
                if best_width == desired || best.is_none() {
                    break;
                }
                // If rounding skipped the target, find the smallest change giving the closest width.
                target = best_width;
            }
            best
        } else if change_by <= maximum_percent {
            // Check minimum widths after rounding so a keyboard retry can move one column.
            match preview(change_by)? {
                Some((_, width)) if width == current => {
                    return Err(YinzError::PaneSizeUnchanged.into());
                },
                Some((spans, _)) => Some(spans),
                None => None,
            }
        } else {
            None
        };
        if let Some(spans) = chosen {
            resizer.apply_spans(spans)?;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    fn can_reduce_pane(
        &self,
        pane_id: &PaneId,
        along: SplitDirection,
        reduce_by: f64,
    ) -> Result<bool> {
        let (pane, min_height) = self
            .geom_and_min_height(pane_id)
            .with_context(|| no_pane_id(pane_id))
            .with_context(|| {
                let axis = match along {
                    SplitDirection::Horizontal => "width",
                    SplitDirection::Vertical => "height",
                };
                format!(
                    "failed to determine if pane {pane_id:?} can reduce {axis} by {reduce_by} %"
                )
            })?;
        let minimum = match along {
            SplitDirection::Horizontal => MIN_TERMINAL_WIDTH,
            SplitDirection::Vertical => min_height,
        };
        let current = size_along(&pane, along);
        let cells = ((space_along(self.display_area, along) as f64 / 100.0) * reduce_by) as usize;
        Ok(current.as_usize().saturating_sub(cells) >= minimum
            && current
                .as_percent()
                .is_some_and(|percent| percent - reduce_by >= RESIZE_PERCENT))
    }

    fn pane_ids_directly_next_to(&self, id: &PaneId, direction: &Direction) -> Result<Vec<PaneId>> {
        self.pane_ids_on_border(id, *direction, direction.invert())
            .with_context(|| format!("failed to find panes {direction} from pane {id:?}"))
    }

    /// Compare the target's border with the facing edge of its neighbors or
    /// the same edge of aligned panes. Count a whole stack once.
    fn pane_ids_on_border(
        &self,
        id: &PaneId,
        direction: Direction,
        candidate_edge: Direction,
    ) -> Result<Vec<PaneId>> {
        let target = self.get_pane_geom(id).with_context(|| no_pane_id(id))?;
        let mut ids = vec![];
        let mut seen = HashSet::new();
        for pid in self.panes.borrow().keys() {
            let pane = self.get_pane_geom(pid).with_context(|| no_pane_id(pid))?;
            if (candidate_edge == direction && pid == id) || !seen.insert(pane) {
                continue;
            }
            if edge(&pane, candidate_edge) == edge(&target, direction) {
                ids.push(*pid);
            }
        }
        Ok(ids)
    }

    /// Follow the aligned panes in one direction up to the nearest shared border.
    fn contiguous_panes_with_alignment(
        &self,
        id: &PaneId,
        borders: &HashSet<usize>,
        alignment: Direction,
        direction: Direction,
    ) -> Result<(usize, Vec<PaneId>)> {
        debug_assert_ne!(alignment.is_horizontal(), direction.is_horizontal());
        let err_context = || {
            format!("failed to find contiguous panes {direction} from pane {id:?} with {alignment} alignment")
        };
        let target = self
            .get_pane_geom(id)
            .with_context(|| no_pane_id(id))
            .with_context(err_context)?;
        let mut aligned: Vec<_> = self
            .pane_ids_on_border(id, alignment, alignment)
            .with_context(|| format!("failed to find panes aligned {alignment} with {id:?}"))
            .with_context(err_context)?
            .into_iter()
            .filter_map(|pid| self.get_pane_geom(&pid).map(|geom| (pid, geom)))
            .collect();
        match direction {
            Direction::Up => aligned.sort_by_key(|(_, pane)| Reverse(pane.y)),
            Direction::Down => aligned.sort_by_key(|(_, pane)| pane.y),
            Direction::Left => aligned.sort_by_key(|(_, pane)| Reverse(pane.x)),
            Direction::Right => aligned.sort_by_key(|(_, pane)| pane.x),
        }

        let mut next = edge(&target, direction);
        aligned.retain(|(_, pane)| {
            if edge(pane, direction.invert()) != next {
                return false;
            }
            next = edge(pane, direction);
            true
        });

        let mut limit = match direction {
            Direction::Up | Direction::Left => 0,
            Direction::Down => self.viewport.y + self.viewport.rows,
            Direction::Right => self.viewport.x + self.viewport.cols,
        };
        let forward = matches!(direction, Direction::Down | Direction::Right);
        for (_, pane) in &aligned {
            let boundary = edge(pane, direction.invert());
            if borders.contains(&boundary) {
                limit = if forward {
                    limit.min(boundary)
                } else {
                    limit.max(boundary)
                };
            }
        }
        aligned.retain(|(_, pane)| {
            let far = edge(pane, direction);
            if forward {
                far <= limit
            } else {
                far >= limit
            }
        });
        if aligned.is_empty() {
            limit = edge(&target, direction);
        }
        Ok((limit, aligned.into_iter().map(|(id, _)| id).collect()))
    }

    fn pane_is_between_borders(
        &self,
        id: &PaneId,
        along: SplitDirection,
        side: Range<usize>,
    ) -> bool {
        self.get_pane_geom(id).is_some_and(|geom| {
            let span = lines_across(&geom, along);
            span.start >= side.start && span.end <= side.end
        })
    }

    fn is_inside_viewport(&self, pane_id: &PaneId) -> bool {
        self.panes
            .borrow()
            .get(pane_id)
            .map(|pane| is_inside_viewport(&self.viewport, &**pane))
            .unwrap_or(false)
    }

    pub(super) fn cycle_target(&self, active: PaneId, forward: bool) -> Option<PaneId> {
        super::ActivePanes::cycle_target(
            self.panes.borrow().iter().map(|(&id, pane)| (id, &**pane)),
            active,
            forward,
        )
    }

    pub(super) fn navigation_target(
        &self,
        source: PaneId,
        direction: Direction,
        action: Navigation,
    ) -> Option<PaneId> {
        let (target, stacked) = {
            let panes = self.panes.borrow();
            let current = panes.get(&source)?;
            let geom = current.current_geom();
            let rendered = (direction.is_vertical() && action != Navigation::MovePane)
                .then(|| current.render_geom());
            panes
                .iter()
                .filter(|(_, pane)| pane.selectable())
                .filter(|(_, pane)| match direction {
                    Direction::Left => {
                        pane.is_directly_left_of(geom) && pane.horizontally_overlaps_with(geom)
                    },
                    Direction::Right => {
                        pane.is_directly_right_of(geom) && pane.horizontally_overlaps_with(geom)
                    },
                    Direction::Up | Direction::Down => {
                        let adjacent = if direction == Direction::Up {
                            pane.is_directly_above(geom)
                        } else {
                            pane.is_directly_below(geom)
                        };
                        if !adjacent {
                            return false;
                        }
                        if let Some(current) = rendered {
                            let candidate = pane.render_geom();
                            current.x < candidate.x + candidate.cols.as_usize()
                                && candidate.x < current.x + current.cols.as_usize()
                        } else {
                            pane.vertically_overlaps_with(geom)
                        }
                    },
                })
                // Vertical movement only enters a stack if no ordinary pane is available.
                .max_by_key(|(_, pane)| {
                    (
                        direction.is_horizontal() || !pane.current_geom().is_stacked(),
                        pane.active_at(),
                    )
                })
                .map(|(&id, pane)| (id, pane.current_geom().is_stacked()))?
        };
        if !stacked {
            return Some(target);
        }
        let mut stack = StackedPanes::new(self.panes.clone());
        match direction {
            Direction::Left | Direction::Right => return stack.flexible_pane_id_in_stack(&target),
            _ if action == Navigation::FocusAdjacent => return None,
            Direction::Up => stack.move_up(&source, &target).ok()?,
            Direction::Down => stack.move_down(&source, &target).ok()?,
        }
        Some(target)
    }
    /// Coming from a neighboring tab, prefer the most recently active pane
    /// touching the entry edge. Panes of different widths can share a right
    /// edge, just as panes of different heights can share a bottom edge.
    pub fn pane_id_on_edge(&self, direction: Direction) -> Option<PaneId> {
        self.panes
            .borrow()
            .iter()
            .filter(|(_, pane)| pane.selectable())
            .max_by(|(_, a), (_, b)| {
                match direction {
                    Direction::Left => a
                        .right_boundary_x_coords()
                        .cmp(&b.right_boundary_x_coords()),
                    Direction::Right => b.x().cmp(&a.x()),
                    Direction::Up => a
                        .bottom_boundary_y_coords()
                        .cmp(&b.bottom_boundary_y_coords()),
                    Direction::Down => b.y().cmp(&a.y()),
                }
                .then_with(|| a.active_at().cmp(&b.active_at()))
            })
            .map(|(&id, _)| id)
    }

    fn horizontal_borders(&self, pane_ids: &[PaneId]) -> HashSet<usize> {
        pane_ids.iter().fold(HashSet::new(), |mut borders, p| {
            if let Some(pane_geom) = self.get_pane_geom(p) {
                borders.insert(pane_geom.y);
                borders.insert(pane_geom.y + pane_geom.rows.as_usize());
            }
            borders
        })
    }
    fn vertical_borders(&self, pane_ids: &[PaneId]) -> HashSet<usize> {
        pane_ids.iter().fold(HashSet::new(), |mut borders, p| {
            let panes = self.panes.borrow();
            if let Some(pane) = panes.get(p) {
                borders.insert(pane.x());
                borders.insert(pane.x() + pane.cols());
            }
            borders
        })
    }
    /// The panes on each side of `id` that span exactly its side, and the direction in which they
    /// would grow over it, in order of preference.
    fn find_panes_to_grow(&self, id: PaneId) -> Result<Vec<(Vec<PaneId>, SplitDirection)>> {
        let panes = self.panes.borrow();
        let Some(closing) = panes.get(&id) else {
            return Ok(vec![]);
        };
        let mut candidates = vec![];
        for direction in [
            Direction::Left,
            Direction::Right,
            Direction::Up,
            Direction::Down,
        ] {
            let along = direction.into();
            let side = lines_across(&closing.current_geom(), along);
            let mut neighbors = self.pane_ids_directly_next_to(&id, &direction)?;
            neighbors.retain(|pid| panes.get(pid).is_some_and(|pane| pane.selectable()));
            // Check the ends before filtering to this span. For a stack, the
            // horizontal borders are those of the whole stack.
            let borders = if direction.is_horizontal() {
                self.horizontal_borders(&neighbors)
            } else {
                self.vertical_borders(&neighbors)
            };
            if borders.contains(&side.start) && borders.contains(&side.end) {
                neighbors.retain(|pid| self.pane_is_between_borders(pid, along, side.clone()));
                candidates.push((neighbors, along));
            }
        }
        Ok(candidates)
    }
    /// The space the panes take up. An axis differs from the display area if the display is too
    /// small for the panes there: they then keep the geometry they had.
    fn occupied_area(&self) -> Size {
        let panes = self.panes.borrow();
        let geoms = || panes.values().map(|pane| pane.current_geom());
        Size {
            cols: geoms()
                .map(|geom| geom.x + geom.cols.as_usize())
                .max()
                .unwrap_or(0),
            rows: geoms()
                .map(|geom| geom.y + geom.rows.as_usize())
                .max()
                .unwrap_or(0),
        }
    }
    /// Lay out the panes along `direction` with `sizes` in place of those they ask for. Returns
    /// `false`, without having changed any pane, if they would not cover `area`.
    fn lay_out_to_fill(
        &mut self,
        area: Size,
        direction: SplitDirection,
        sizes: &RequestedSizes,
    ) -> bool {
        let mut pane_resizer = PaneResizer::new(self.panes.clone());
        pane_resizer
            .preview(direction, space_along(area, direction), |id, size| {
                if let Some(requested) = sizes.get(&id) {
                    *size = *requested;
                }
            })
            .is_ok_and(|spans| {
                self.spans_fill(area, direction, &spans) && pane_resizer.apply_spans(spans).is_ok()
            })
    }
    /// Give the panes the constraints of `sizes`, for the next layout. They keep their cells.
    fn request_sizes(&mut self, direction: SplitDirection, sizes: &RequestedSizes) {
        for (id, size) in sizes {
            let Some(stack) = self
                .panes
                .borrow()
                .get(id)
                .map(|pane| pane.current_geom().stacked)
            else {
                continue;
            };
            // All of a stack has its width. Only the expanded pane has its height.
            for (other_id, pane) in self.panes.borrow_mut().iter_mut() {
                let mut geom = pane.current_geom();
                let shares_width = stack.is_some()
                    && geom.stacked == stack
                    && direction == SplitDirection::Horizontal;
                if other_id != id && !shares_width {
                    continue;
                }
                let current = match direction {
                    SplitDirection::Horizontal => &mut geom.cols,
                    SplitDirection::Vertical => &mut geom.rows,
                };
                current.constraint = size.constraint;
                if pane.geom_override().is_some() {
                    pane.set_geom_override(geom);
                } else {
                    pane.set_geom(geom);
                }
            }
        }
    }
    /// Stretch the cells of `panes` over the space of a closed pane next to them. What they ask for
    /// stays as it is, so the next layout gives them that. Returns `false`, without having changed
    /// any pane, if they do not border the space.
    fn stretch_over(
        &mut self,
        closed: &PaneGeom,
        panes: &[PaneId],
        direction: SplitDirection,
    ) -> bool {
        let extent = |geom: &PaneGeom| match direction {
            SplitDirection::Horizontal => geom.x..geom.x + geom.cols.as_usize(),
            SplitDirection::Vertical => geom.y..geom.y + geom.rows.as_usize(),
        };
        let freed = extent(closed);
        let mut stretched: HashMap<PaneId, PaneGeom> = HashMap::new();
        for id in panes {
            let Some(whole) = self.get_pane_geom(id) else {
                return false;
            };
            let from_the_end = extent(&whole).start == freed.end;
            if !from_the_end && extent(&whole).end != freed.start {
                return false;
            }
            // In a stack, every pane gets wider, but only the expanded one gets higher.
            let grid = self.panes.borrow();
            let mut members: Vec<_> = grid
                .iter()
                .map(|(member_id, pane)| (*member_id, pane.current_geom()))
                .filter(|(member_id, geom)| {
                    member_id == id || (whole.is_stacked() && geom.stacked == whole.stacked)
                })
                .collect();
            members.sort_by_key(|(_, geom)| geom.y);
            let Some(expanded) = members
                .iter()
                .position(|(_, geom)| !geom.is_collapsed_in_stack())
            else {
                return false;
            };
            for (index, (member_id, mut geom)) in members.into_iter().enumerate() {
                match direction {
                    SplitDirection::Horizontal => {
                        geom.cols.set_inner(geom.cols.as_usize() + freed.len());
                        if from_the_end {
                            geom.x = freed.start;
                        }
                    },
                    SplitDirection::Vertical => {
                        if index == expanded {
                            geom.rows.set_inner(geom.rows.as_usize() + freed.len());
                        }
                        if from_the_end && index <= expanded {
                            geom.y -= freed.len();
                        } else if !from_the_end && index > expanded {
                            geom.y += freed.len();
                        }
                    },
                }
                stretched.insert(member_id, geom);
            }
        }
        let mut panes = self.panes.borrow_mut();
        for (id, geom) in stretched {
            if let Some(pane) = panes.get_mut(&id) {
                if pane.geom_override().is_some() {
                    pane.set_geom_override(geom);
                } else {
                    pane.set_geom(geom);
                }
            }
        }
        true
    }
    /// Whether the panes cover `area` without overlapping once `spans` are applied.
    fn spans_fill(&self, area: Size, direction: SplitDirection, spans: &[Span]) -> bool {
        // A pane has a span in every row or column it crosses, and they can disagree.
        let mut areas = HashSet::new();
        for span in spans {
            let Some(geom) = span.pid.and_then(|id| self.get_pane_geom(&id)) else {
                return false;
            };
            let (cols, rows) = (geom.cols.as_usize(), geom.rows.as_usize());
            areas.insert(match direction {
                SplitDirection::Horizontal => (span.pos, geom.y, span.size.as_usize(), rows),
                SplitDirection::Vertical => (geom.x, span.pos, cols, span.size.as_usize()),
            });
        }
        let areas: Vec<_> = areas.into_iter().collect();
        let overlap = |a: &(usize, usize, usize, usize), b: &(usize, usize, usize, usize)| {
            a.0 < b.0 + b.2 && b.0 < a.0 + a.2 && a.1 < b.1 + b.3 && b.1 < a.1 + a.3
        };
        areas.iter().map(|area| area.2 * area.3).sum::<usize>() == area.cols * area.rows
            && areas
                .iter()
                .enumerate()
                .all(|(i, area)| !areas[..i].iter().any(|other| overlap(area, other)))
    }
    /// Whether a pane with a fixed size along `direction` leaves some lines of `area` to others.
    /// The panes in those lines may then be unable to grow past it.
    fn fixed_panes_confine_others(&self, area: Size, direction: SplitDirection) -> bool {
        let all_lines = match direction {
            SplitDirection::Horizontal => 0..area.rows,
            SplitDirection::Vertical => 0..area.cols,
        };
        let panes = self.panes.borrow();
        panes.iter().any(|(id, pane)| {
            !pane.current_geom().is_collapsed_in_stack()
                && self.get_pane_geom(id).is_some_and(|geom| {
                    size_along(&geom, direction).is_fixed()
                        && lines_across(&geom, direction) != all_lines
                })
        })
    }
    /// The flexible panes in the rows or columns of a closed pane, with the lines they cross.
    fn flexible_panes_in_line(
        &self,
        closed: &PaneGeom,
        direction: SplitDirection,
    ) -> Vec<(PaneId, Range<usize>, f64)> {
        let closed_lines = lines_across(closed, direction);
        self.panes
            .borrow()
            .iter()
            .filter(|(_, pane)| !pane.current_geom().is_collapsed_in_stack())
            .filter_map(|(id, _)| {
                let geom = self.get_pane_geom(id)?;
                let percent = size_along(&geom, direction).as_percent()?;
                Some((*id, lines_across(&geom, direction), percent))
            })
            .filter(|(_, lines, _)| {
                lines.start < closed_lines.end && closed_lines.start < lines.end
            })
            .collect()
    }
    /// The sizes with which the flexible panes in line with a closed pane share out its
    /// percentage, in proportion to those they have. `None` if there is nothing to share out, or
    /// if one of them reaches past the closed pane, into a line that has all of its percentages.
    fn shares_after_closing(
        &self,
        closed: &PaneGeom,
        direction: SplitDirection,
    ) -> Option<RequestedSizes> {
        let freed = size_along(closed, direction).as_percent()?;
        let closed_lines = lines_across(closed, direction);
        let panes = self.flexible_panes_in_line(closed, direction);
        if panes
            .iter()
            .any(|(_, lines, _)| lines.start < closed_lines.start || closed_lines.end < lines.end)
        {
            return None;
        }
        let mut shares: HashMap<PaneId, f64> = HashMap::new();
        for line in panes.iter().map(|(_, lines, _)| lines.start) {
            let in_line = || panes.iter().filter(|(_, lines, _)| lines.contains(&line));
            let total: f64 = in_line().map(|(_, _, percent)| percent).sum();
            for (id, _, percent) in in_line() {
                let share = percent * (total + freed) / total;
                let previous = *shares.entry(*id).or_insert(share);
                if !share.is_finite() || (previous - share).abs() > 1e-6 {
                    return None;
                }
            }
        }
        let shares = shares.into_iter();
        Some(
            shares
                .map(|(id, share)| (id, Dimension::percent(share)))
                .collect(),
        )
        .filter(|sizes: &RequestedSizes| !sizes.is_empty())
    }
    /// The sizes with which `panes` take over the space `freed` by a closed pane next to them.
    /// `None` if it takes making a fixed-size pane larger and `grow_fixed` is not set.
    fn grown_sizes(
        &self,
        panes: &[PaneId],
        direction: SplitDirection,
        freed: Dimension,
        grow_fixed: bool,
    ) -> Option<RequestedSizes> {
        let mut sizes = HashMap::new();
        for id in panes {
            let geom = self.get_pane_geom(id)?;
            let size = size_along(&geom, direction);
            if size.is_fixed() {
                let is_ui_pane = self
                    .panes
                    .borrow()
                    .get(id)
                    .is_some_and(|pane| super::is_ui_pane(&**pane));
                if !grow_fixed || is_ui_pane {
                    return None;
                }
            }
            let grown = match (size.as_percent(), freed.as_percent()) {
                (percent, Some(freed)) => Dimension::percent(percent.unwrap_or(0.0) + freed),
                (None, None) => Dimension::fixed(size.as_usize() + freed.as_usize()),
                // The flexible panes share whatever the fixed ones leave.
                (Some(_), None) => size,
            };
            let id = if geom.is_stacked() {
                StackedPanes::new(self.panes.clone()).flexible_pane_id_in_stack(id)
            } else {
                Some(*id)
            };
            if let Some(id) = id {
                sizes.insert(id, grown);
            }
        }
        Some(sizes)
    }
    pub fn fill_space_over_pane(&mut self, id: PaneId) -> bool {
        // true => removed the pane from the grid and gave its space to other panes if any could
        // take it
        // false => no pane borders this one, so didn't do anything
        let Some(freed_space) = self
            .panes
            .borrow()
            .get(&id)
            .map(|pane| pane.position_and_size())
        else {
            return false;
        };
        if freed_space.is_stacked() {
            let successfully_filled_space = StackedPanes::new(self.panes.clone())
                .fill_space_over_pane_in_stack(&id)
                .unwrap_or(false);
            if successfully_filled_space {
                return true;
            }
        }
        let is_flexible = freed_space.cols.is_percent() && freed_space.rows.is_percent();
        let candidates = match self.find_panes_to_grow(id) {
            Ok(candidates) if candidates.is_empty() && is_flexible => return false,
            Ok(candidates) => candidates,
            Err(e) => {
                log::error!("Failed to find panes to grow over {:?}: {:?}", id, e);
                vec![]
            },
        };
        // In an axis where the display is too small for the panes, they still have the geometry of
        // a larger one. Closing a pane there works as it would have in the larger one.
        let area = self.occupied_area();
        self.panes.borrow_mut().remove(&id);
        let directions = [SplitDirection::Horizontal, SplitDirection::Vertical];
        let grown = |grid: &Self, grow_fixed: bool| -> Vec<(SplitDirection, RequestedSizes)> {
            candidates
                .iter()
                .filter_map(|(panes, direction)| {
                    let freed = size_along(&freed_space, *direction);
                    // The space of a fixed pane goes to every flexible pane, unless none can take
                    // it.
                    if freed.is_fixed() && !grow_fixed {
                        return None;
                    }
                    let sizes = grid.grown_sizes(panes, *direction, freed, grow_fixed)?;
                    Some((*direction, sizes))
                })
                .collect()
        };
        // Fixed panes keep their size as long as flexible ones can fill the space.
        let mut ways = grown(self, false);
        if let Some((direction, _)) = ways.first()
            && !self.fixed_panes_confine_others(area, *direction)
        {
            // This fills any display that has room for the panes. While it does not, another way
            // might, but would leave the panes with other shares in a larger one.
            ways.truncate(1);
        } else {
            for direction in directions {
                let shares = self.shares_after_closing(&freed_space, direction);
                ways.extend(shares.map(|shares| (direction, shares)));
                ways.push((direction, RequestedSizes::new()));
            }
            ways.extend(grown(self, true));
        }
        let filled = ways
            .iter()
            .any(|(direction, sizes)| self.lay_out_to_fill(area, *direction, sizes));
        let display = self.display_area;
        let covered = filled || {
            log::warn!("No pane could fill the space of {:?}", id);
            // It still has to go to a pane, which gets its share once the display has room for it.
            let way = ways.iter().find(|(direction, sizes)| {
                let grows_fixed = sizes.keys().any(|id| {
                    self.get_pane_geom(id)
                        .is_some_and(|geom| size_along(&geom, *direction).is_fixed())
                });
                let others_can_grow = || {
                    let flexible = self.flexible_panes_in_line(&freed_space, *direction);
                    !flexible.is_empty()
                };
                !sizes.is_empty() && !(grows_fixed && others_can_grow())
            });
            if let Some((direction, sizes)) = way {
                self.request_sizes(*direction, sizes);
            }
            // A gap until then would lead the next layout to move panes from other rows into it.
            candidates.iter().any(|(panes, direction)| {
                way.is_none_or(|(way, _)| way == direction)
                    && self.stretch_over(&freed_space, panes, *direction)
            })
        };
        // The remaining panes may fit the display now.
        let to_lay_out = directions.into_iter().filter(|direction| {
            !covered || space_along(area, *direction) != space_along(display, *direction)
        });
        for direction in to_lay_out {
            let _ = self.layout(direction, space_along(display, direction));
        }
        true
    }
    pub fn find_room_for_new_pane(
        &self,
        cursor_height_width_ratio: Option<usize>,
        folded_stacks: &HashMap<PaneId, usize>,
    ) -> Option<(PaneId, SplitDirection)> {
        let panes = self.panes.borrow();
        room_in_geometries(
            panes
                .iter()
                // UI panes (eg. the tab and status bars) are never split, even before their
                // plugin has loaded and marked itself unselectable.
                .filter(|(id, pane)| {
                    !super::is_ui_pane(&***pane) && !folded_stacks.contains_key(id)
                })
                .map(|(id, pane)| {
                    (
                        *id,
                        pane.current_geom(),
                        pane.min_width(),
                        pane.min_height(),
                    )
                }),
            cursor_height_width_ratio,
        )
    }

    pub fn split_pane(
        &self,
        active_pane_id: &PaneId,
        cursor_height_width_ratio: Option<usize>,
    ) -> Option<(PaneId, SplitDirection)> {
        // right now the minimum here is hard-coded to a sane "I don't want my terminal smaller"
        // number, but we might want to change this to be a percentage of the current screen if it
        // feels better
        let geom = self.get_pane_geom(active_pane_id)?;
        let ratio = cursor_height_width_ratio.unwrap_or(DEFAULT_CURSOR_HEIGHT_WIDTH_RATIO);
        split_direction(&geom, ratio, 30 * 2, 10 * 2).map(|direction| (*active_pane_id, direction))
    }
    pub fn has_room_for_new_stacked_pane(&self, folded_stacks: &HashMap<PaneId, usize>) -> bool {
        let panes = self.panes.borrow();
        if panes
            .iter()
            .any(|(id, _)| self.has_room_in_folded_stack(id, folded_stacks) == Some(true))
        {
            return true;
        }
        panes.values().any(|pane| {
            let geom = pane.current_geom();
            pane.selectable()
                && geom.is_expanded_in_stack()
                && geom.rows.as_usize() > MIN_TERMINAL_HEIGHT
        })
    }
    /// Whether the stack that a stack list unfolds into has room for another member. `folded_stacks`
    /// has the header rows above the open pane of each list, one more than the list has members.
    pub fn has_room_in_folded_stack(
        &self,
        open_pane: &PaneId,
        folded_stacks: &HashMap<PaneId, usize>,
    ) -> Option<bool> {
        let rows = self.get_pane_geom(open_pane)?.rows.as_usize();
        let hidden_members = folded_stacks.get(open_pane)?.saturating_sub(2);
        Some(rows > MIN_TERMINAL_HEIGHT + hidden_members)
    }
    pub fn room_left_in_stack_of_pane_id(&mut self, pane_id: &PaneId) -> Option<usize> {
        StackedPanes::new(self.panes.clone()).room_left_in_stack_of_pane_id(pane_id)
    }
    pub fn make_room_in_stack_for_pane(&mut self) -> Result<PaneGeom> {
        StackedPanes::new(self.panes.clone()).make_room_for_new_pane()
    }
    pub fn make_room_in_stack_of_pane_id_for_pane(&mut self, pane_id: &PaneId) -> Result<PaneGeom> {
        StackedPanes::new(self.panes.clone()).make_room_for_new_pane_in_stack(pane_id)
    }
    /// The panes that share the side of `root_pane_id` in `direction` and do not reach past its
    /// ends, or none if they leave a part of that side to others.
    pub fn direct_neighboring_pane_ids(
        &self,
        root_pane_id: &PaneId,
        direction: Direction,
    ) -> Vec<PaneId> {
        let Some(root) = self.get_pane_geom(root_pane_id) else {
            log::error!("Could nto find root pane geom");
            return vec![];
        };
        let Ok(ResizeNeighbors {
            opposite: mut neighbors,
            ..
        }) = self.resize_neighbors(root_pane_id, direction)
        else {
            match direction {
                Direction::Up | Direction::Down => {
                    log::error!("Could not find neighbor pane ids above")
                },
                Direction::Left => log::error!("Could not find neighbor pane ids to the left"),
                Direction::Right => log::error!("Could not find neighbor pane ids to the right"),
            }
            return vec![];
        };
        let along = direction.into();
        let side = lines_across(&root, along);
        let mut reaches_start = false;
        let mut reaches_end = false;
        neighbors.retain(|id| {
            let Some(geom) = self.get_pane_geom(id) else {
                return false;
            };
            let span = lines_across(&geom, along);
            if span.start < side.start || span.end > side.end {
                return false;
            }
            reaches_start |= span.start == side.start;
            reaches_end |= span.end == side.end;
            true
        });
        if reaches_start && reaches_end {
            neighbors
        } else {
            vec![]
        }
    }
    /// Let `pane_id` take a strip along its whole side in `direction`, as deep as the shallowest
    /// of its neighbors there, by stacking it with the neighbors of that depth. The deeper ones
    /// keep what the strip leaves of them. A stack among them counts as one pane and moves as a
    /// whole.
    ///
    /// Returns the panes whose geometry changed, or `None` if the neighbors cannot make room. No
    /// geometry has changed then.
    pub fn stack_pane(&mut self, pane_id: &PaneId, direction: Direction) -> Option<Vec<PaneId>> {
        let neighbors = self.direct_neighboring_pane_ids(pane_id, direction);
        if neighbors.is_empty() {
            return None;
        }
        let before: Vec<(PaneId, PaneGeom)> = self
            .panes
            .borrow()
            .iter()
            .map(|(id, pane)| (*id, pane.position_and_size()))
            .collect();
        let stacked = self.stack_with_neighbors(pane_id, &neighbors, direction);
        let mut panes = self.panes.borrow_mut();
        let changed = before.into_iter().filter(|(id, geom)| {
            panes
                .get(id)
                .is_some_and(|pane| pane.position_and_size() != *geom)
        });
        match stacked {
            Ok(()) => Some(changed.map(|(id, _)| id).collect()),
            Err(error) => {
                log::debug!("Not stacking {pane_id:?} with the panes {direction} of it: {error:#}");
                for (id, geom) in changed.collect::<Vec<_>>() {
                    if let Some(pane) = panes.get_mut(&id) {
                        pane.set_geom(geom);
                    }
                }
                None
            },
        }
    }
    fn stack_with_neighbors(
        &mut self,
        pane_id: &PaneId,
        neighbors: &[PaneId],
        direction: Direction,
    ) -> Result<()> {
        let mut stacked_panes = StackedPanes::new(self.panes.clone());
        let mut units = stacked_panes.units_of(neighbors)?;
        units.sort_by_key(|unit| (unit.geom.y, unit.geom.x));
        if !units
            .iter()
            .all(|unit| self.pane_ids_are_all_selectable(&unit.pane_ids))
        {
            return Err(anyhow!("one of them cannot be selected"));
        }
        let root = self
            .get_pane_geom(pane_id)
            .with_context(|| no_pane_id(pane_id))?;
        if !units_line_side(&root, &units, direction) {
            return Err(anyhow!("they do not line its side"));
        }
        let along = SplitDirection::from(direction);
        let depth = |unit: &PaneUnit| size_along(&unit.geom, along);
        let (shallowest, deeper): (Vec<PaneUnit>, Vec<PaneUnit>) = {
            let least = units.iter().map(|unit| depth(unit).as_usize()).min();
            units
                .into_iter()
                .partition(|unit| Some(depth(unit).as_usize()) == least)
        };
        // The one whose percentage the stack adds to the root's: everything the strip leaves of
        // the other neighbors gives up just as much.
        let strip = depth(shallowest.first().context("no panes to stack with")?);
        let strip_percent = strip
            .as_percent()
            .context("panes of a fixed size cannot be combined")?;
        for unit in &deeper {
            let mut geom = unit.geom;
            let depth = match along {
                SplitDirection::Horizontal => &mut geom.cols,
                SplitDirection::Vertical => &mut geom.rows,
            };
            depth
                .reduce_by(strip_percent, strip.as_usize())
                .context("a pane of a fixed size cannot shrink")?;
            if depth.as_percent().is_none_or(|percent| percent <= 0.0) {
                return Err(anyhow!("a pane is only deeper by a rounded cell"));
            }
            match direction {
                Direction::Down => geom.y += strip.as_usize(),
                Direction::Right => geom.x += strip.as_usize(),
                Direction::Up | Direction::Left => {},
            }
            stacked_panes.set_unit_geom(unit, geom)?;
        }
        let shallowest: Vec<_> = shallowest
            .iter()
            .filter_map(|unit| unit.pane_ids.first().copied())
            .collect();
        stacked_panes.combine_to_stack(pane_id, &shallowest, along)
    }
    pub fn unstack_pane_up(&mut self, pane_id: &PaneId) -> Option<Vec<PaneId>> {
        let pane_is_stacked = self
            .get_pane_geom(pane_id)
            .map(|pane_geom| pane_geom.is_stacked())
            .unwrap_or(false);
        if pane_is_stacked {
            StackedPanes::new(self.panes.clone()).break_pane_out_of_stack(pane_id)
        } else {
            None
        }
    }
    fn pane_ids_are_all_selectable(&self, pane_ids: &[PaneId]) -> bool {
        let panes = self.panes.borrow();
        !pane_ids.is_empty()
            && pane_ids
                .iter()
                .all(|p| panes.get(p).map(|pane| pane.selectable()).unwrap_or(false))
    }
    pub fn next_stack_id(&self) -> usize {
        StackedPanes::new(self.panes.clone()).next_stack_id()
    }
    pub fn make_pane_stacked(&mut self, pane_id: &PaneId) -> Result<()> {
        let mut geom_of_active_pane = self
            .get_pane_geom(pane_id)
            .ok_or_else(|| anyhow!("Failed to get pane geom"))?;
        geom_of_active_pane.stacked = Some(self.next_stack_id());
        self.panes
            .borrow_mut()
            .get_mut(pane_id)
            .ok_or_else(|| anyhow!("Failed to get pane geom"))?
            .set_geom(geom_of_active_pane);
        Ok(())
    }
    pub(super) fn unstack_pane(&mut self, pane_id: &PaneId) {
        if let Some(pane) = self.panes.borrow_mut().get_mut(pane_id) {
            let mut geom = pane.current_geom();
            geom.stacked = None;
            pane.set_geom(geom);
        }
    }
}

/// A later relayout may reject the constraints, or the caller may defer it. The two
/// regions must already partition the original rectangle, including an odd last cell.
pub fn split(direction: SplitDirection, rect: &PaneGeom) -> Option<(PaneGeom, PaneGeom)> {
    let space = match direction {
        SplitDirection::Vertical => rect.cols,
        SplitDirection::Horizontal => rect.rows,
    };
    let mut first = Dimension::percent(space.as_percent()? / 2.0);
    let mut second = first;
    let cells = space.as_usize();
    if cells < 2 {
        return None;
    }
    first.set_inner(cells / 2);
    second.set_inner(cells - first.as_usize());
    let mut existing = *rect;
    let mut new = PaneGeom {
        logical_position: None,
        ..*rect
    };
    match direction {
        SplitDirection::Vertical => {
            existing.cols = first;
            new.x = rect.x.checked_add(first.as_usize())?;
            new.cols = second;
        },
        SplitDirection::Horizontal => {
            existing.rows = first;
            new.y = rect.y.checked_add(first.as_usize())?;
            new.rows = second;
        },
    }
    Some((existing, new))
}

/// The direction to divide a pane in, if it can be. A dimension can be divided if it is flexible
/// and larger than its minimum. The rows of a pane are divided if they are the longer side, at
/// `ratio` columns to a row, or if its columns are fixed.
fn split_direction(
    geom: &PaneGeom,
    ratio: usize,
    min_cols: usize,
    min_rows: usize,
) -> Option<SplitDirection> {
    let rows_fit = geom.rows.is_percent() && geom.rows.as_usize() > min_rows;
    let cols_fit = geom.cols.is_percent() && geom.cols.as_usize() > min_cols;
    let prefers_rows = geom.rows.as_usize() * ratio > geom.cols.as_usize();
    if rows_fit && (prefers_rows || geom.cols.is_fixed()) {
        Some(SplitDirection::Horizontal)
    } else if cols_fit {
        Some(SplitDirection::Vertical)
    } else {
        None
    }
}

/// Selects the largest splittable pane with deterministic ID tie-breaking.
fn room_in_geometries<K: Copy + Ord>(
    panes: impl Iterator<Item = (K, PaneGeom, usize, usize)>,
    ratio: Option<usize>,
) -> Option<(K, SplitDirection)> {
    let ratio = ratio.unwrap_or(DEFAULT_CURSOR_HEIGHT_WIDTH_RATIO);
    panes
        .filter(|(_, geom, _, _)| {
            !geom.is_stacked()
                && geom.cols.as_usize() >= MIN_TERMINAL_WIDTH
                && geom.rows.as_usize() >= MIN_TERMINAL_HEIGHT
        })
        .filter_map(|(id, geom, min_width, min_height)| {
            split_direction(&geom, ratio, min_width * 2, min_height * 2)
                .map(|direction| (id, geom, direction))
        })
        .max_by_key(|(id, geom, _)| (geom.rows.as_usize() * geom.cols.as_usize(), *id))
        .map(|(id, _, direction)| (id, direction))
}

#[cfg(test)]
#[path = "unit/tiled_pane_grid_tests.rs"]
mod tests;
