use super::is_inside_viewport;
use super::pane_resizer::{self, PaneResizer, Span};
use super::stacked_panes::StackedPanes;
use crate::pane::{MIN_TERMINAL_HEIGHT, MIN_TERMINAL_WIDTH};
use crate::{pane::TiledGridPane, panes::PaneId};
use std::cmp::{Ordering, Reverse};
use std::collections::{HashMap, HashSet};
use yinz_runtime::errors::prelude::*;
use yinz_types::geometry::{Direction, Resize, ResizeStrategy};
use yinz_types::{
    geometry::SplitDirection,
    pane_size::{Dimension, PaneGeom, Size, Viewport},
};

use std::cell::RefCell;
use std::ops::Range;
use std::rc::Rc;

pub const RESIZE_PERCENT: f64 = 5.0;
const DEFAULT_CURSOR_HEIGHT_WIDTH_RATIO: usize = 4;

type BorderAndPaneIds = (usize, Vec<PaneId>);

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

/// The sizes some panes ask for along one direction. A stack goes by the id of its expanded pane,
/// like in the resizer.
type RequestedSizes = HashMap<PaneId, Dimension>;

pub struct TiledPaneGrid<'a, G: TiledGridPane + ?Sized> {
    panes: Rc<RefCell<HashMap<PaneId, &'a mut G>>>,
    display_area: Viewport, // includes all panes (including eg. the status bar and tab bar in the default layout); a tab fills the screen, so its x/y is always (0, 0)
    viewport: Viewport,     // includes all non-UI panes
}

impl<'a, G: TiledGridPane + ?Sized> TiledPaneGrid<'a, G> {
    pub fn new(
        panes: impl IntoIterator<Item = (&'a PaneId, &'a mut Box<G>)>,
        panes_to_hide: &HashSet<PaneId>,
        display_area: Viewport,
        viewport: Viewport,
    ) -> Self {
        let panes: HashMap<_, _> = panes
            .into_iter()
            .filter(|(p_id, _)| !panes_to_hide.contains(p_id))
            .map(|(p_id, p)| (*p_id, p.as_mut()))
            .collect();
        TiledPaneGrid {
            panes: Rc::new(RefCell::new(panes)),
            display_area,
            viewport,
        }
    }

    pub fn layout(&mut self, direction: SplitDirection, space: usize) -> Result<()> {
        let mut pane_resizer = PaneResizer::new(self.panes.clone());
        if super::only_bars(self.panes.borrow().values().map(|pane| &**pane)) {
            // No pane takes the area between them, until a content pane is placed there.
            pane_resizer.keep_gaps(match direction {
                SplitDirection::Horizontal => self.display_area.cols,
                SplitDirection::Vertical => self.display_area.rows,
            });
        }
        pane_resizer.layout(direction, space)
    }
    pub fn get_pane_geom(&self, pane_id: &PaneId) -> Option<PaneGeom> {
        let panes = self.panes.borrow();
        let pane_to_check = panes.get(pane_id)?;
        let pane_geom = pane_to_check.current_geom();
        if pane_geom.is_stacked() {
            let mut stack_geom =
                StackedPanes::new(self.panes.clone()).position_and_size_of_stack(pane_id);
            if let Some(stack_geom) = stack_geom.as_mut() {
                stack_geom.stacked = pane_geom.stacked; // to get the stack id
            }
            stack_geom
        } else {
            Some(pane_geom)
        }
    }

    fn pane_is_flexible(&self, direction: SplitDirection, pane_id: &PaneId) -> Result<bool> {
        let err_context =
            || format!("failed to determine if pane {pane_id:?} is flexible in {direction:?}");

        let pane_geom = self
            .get_pane_geom(pane_id)
            .with_context(|| no_pane_id(pane_id))
            .with_context(err_context)?;
        Ok(!match direction {
            SplitDirection::Vertical => pane_geom.rows,
            SplitDirection::Horizontal => pane_geom.cols,
        }
        .is_fixed())
    }
    fn neighbor_pane_ids(&self, pane_id: &PaneId, direction: Direction) -> Result<Vec<PaneId>> {
        let err_context = || "Failed to get neighboring panes".to_string();
        // Shorthand
        use Direction as Dir;
        let mut neighbor_terminals = self
            .pane_ids_directly_next_to(pane_id, &direction)
            .with_context(err_context)?;

        let neighbor_terminal_borders: HashSet<_> = if direction.is_horizontal() {
            neighbor_terminals
                .iter()
                .filter_map(|t| self.get_pane_geom(t).map(|p| p.y))
                .collect()
        } else {
            neighbor_terminals
                .iter()
                .filter_map(|t| self.get_pane_geom(t).map(|p| p.x))
                .collect()
        };

        // Only return those neighbors that are aligned and between pane borders
        let (some_direction, other_direction) = match direction {
            Dir::Left | Dir::Right => (Dir::Up, Dir::Down),
            Dir::Down | Dir::Up => (Dir::Left, Dir::Right),
        };
        let (some_borders, _some_terminals) = self
            .contiguous_panes_with_alignment(
                pane_id,
                &neighbor_terminal_borders,
                &direction,
                &some_direction,
            )
            .with_context(err_context)?;
        let (other_borders, _other_terminals) = self
            .contiguous_panes_with_alignment(
                pane_id,
                &neighbor_terminal_borders,
                &direction,
                &other_direction,
            )
            .with_context(err_context)?;
        neighbor_terminals.retain(|t| {
            if direction.is_horizontal() {
                self.pane_is_between_horizontal_borders(t, some_borders, other_borders)
            } else {
                self.pane_is_between_vertical_borders(t, some_borders, other_borders)
            }
        });
        Ok(neighbor_terminals)
    }

    // Check if panes in the desired direction can be resized. Returns the maximum resize that's
    // possible (at most `change_by`).
    pub fn can_change_pane_size(
        &self,
        pane_id: &PaneId,
        strategy: &ResizeStrategy,
        change_by: (f64, f64),
    ) -> Result<bool> {
        let err_context = || format!("failed to determine if pane {pane_id:?} can {strategy}");

        if let Some(direction) = strategy.direction {
            if !self
                .pane_is_flexible(direction.into(), pane_id)
                .with_context(err_context)?
            {
                let pane_ids = vec![*pane_id];
                return Err(YinzError::CantResizeFixedPanes { pane_ids }).with_context(err_context);
            }
            let pane_ids = self
                .neighbor_pane_ids(pane_id, direction)
                .with_context(err_context)?;

            let fixed_panes: Vec<PaneId> = pane_ids
                .iter()
                .filter(|p| !self.pane_is_flexible(direction.into(), p).unwrap_or(false))
                .copied()
                .collect();
            if !fixed_panes.is_empty() {
                let pane_ids = fixed_panes;
                return Err(YinzError::CantResizeFixedPanes { pane_ids }).with_context(err_context);
            }
            if pane_ids.is_empty() {
                // A pane at the viewport boundary has no neighbor to resize against.
                return Ok(false);
            }

            if direction.is_horizontal() {
                match strategy.resize {
                    Resize::Increase => {
                        for id in pane_ids {
                            if !self
                                .can_reduce_pane_width(&id, change_by.0)
                                .with_context(err_context)?
                            {
                                return Ok(false);
                            }
                        }
                        Ok(true)
                    },
                    Resize::Decrease => self
                        .can_reduce_pane_width(pane_id, change_by.0)
                        .with_context(err_context),
                }
            } else {
                match strategy.resize {
                    Resize::Increase => {
                        for id in pane_ids {
                            if !self
                                .can_reduce_pane_height(&id, change_by.1)
                                .with_context(err_context)?
                            {
                                return Ok(false);
                            }
                        }
                        Ok(true)
                    },
                    Resize::Decrease => self
                        .can_reduce_pane_height(pane_id, change_by.1)
                        .with_context(err_context),
                }
            }
        } else {
            // Undirected resize, this is checked elsewhere
            Ok(true)
        }
    }

    /// Change a tiled panes size based on the given strategy.
    ///
    /// Returns true upon successful resize, false otherwise.
    pub fn change_pane_size(
        &mut self,
        pane_id: &PaneId,
        strategy: &ResizeStrategy,
        change_by: (f64, f64),
    ) -> Result<bool> {
        let err_context = || format!("failed to {strategy} by {change_by:?} for pane {pane_id:?}");
        // Shorthand
        use Direction as Dir;
        let mut fixed_panes_blocking_resize = vec![];

        // Default behavior is to only increase pane size, unless the direction being resized to is
        // a boundary. In this case, decrease size from the other side (invert strategy)!
        let can_invert_strategy_if_needed = strategy.resize_increase()  // Only invert when increasing
            && strategy.invert_on_boundaries          // Only invert if configured to do so
            && strategy.direction.is_some(); // Only invert if there's a direction

        let mut can_change = |strategy: &ResizeStrategy| match self
            .can_change_pane_size(pane_id, strategy, change_by)
        {
            Ok(can_change) => Ok(can_change),
            Err(err) => match err.downcast_ref::<YinzError>() {
                Some(YinzError::CantResizeFixedPanes { pane_ids }) => {
                    fixed_panes_blocking_resize.extend_from_slice(pane_ids);
                    Ok(false)
                },
                _ => Err(err),
            },
        };
        let can_change_pane_size_in_main_direction = can_change(strategy)?;
        let can_change_pane_size_in_inverted_direction = if can_invert_strategy_if_needed {
            can_change(&strategy.invert())?
        } else {
            false
        };
        if strategy.direction.is_some()
            && !can_change_pane_size_in_main_direction
            && !can_change_pane_size_in_inverted_direction
        {
            // we can't resize in any direction, not playing the blame game, but I'm looking at
            // you: fixed_panes_blocking_resize
            return Err(YinzError::CantResizeFixedPanes {
                pane_ids: fixed_panes_blocking_resize,
            })
            .with_context(err_context);
        }
        let strategy = if can_change_pane_size_in_main_direction {
            *strategy
        } else {
            strategy.invert()
        };

        if let Some(direction) = strategy.direction {
            let mut neighbor_terminals = self
                .pane_ids_directly_next_to(pane_id, &direction)
                .with_context(err_context)?;
            if neighbor_terminals.is_empty() {
                // Nothing to do.
                return Ok(false);
            }

            let neighbor_terminal_borders: HashSet<_> = if direction.is_horizontal() {
                neighbor_terminals
                    .iter()
                    .filter_map(|p| self.get_pane_geom(p).map(|p| p.y))
                    .collect()
            } else {
                neighbor_terminals
                    .iter()
                    .filter_map(|p| self.get_pane_geom(p).map(|p| p.x))
                    .collect()
            };

            // Only resize those neighbors that are aligned and between pane borders
            let (some_direction, other_direction) = match direction {
                Dir::Left | Dir::Right => (Dir::Up, Dir::Down),
                Dir::Down | Dir::Up => (Dir::Left, Dir::Right),
            };
            let (some_borders, some_terminals) = self
                .contiguous_panes_with_alignment(
                    pane_id,
                    &neighbor_terminal_borders,
                    &direction,
                    &some_direction,
                )
                .with_context(err_context)?;
            let (other_borders, other_terminals) = self
                .contiguous_panes_with_alignment(
                    pane_id,
                    &neighbor_terminal_borders,
                    &direction,
                    &other_direction,
                )
                .with_context(err_context)?;
            neighbor_terminals.retain(|t| {
                if direction.is_horizontal() {
                    self.pane_is_between_horizontal_borders(t, some_borders, other_borders)
                } else {
                    self.pane_is_between_vertical_borders(t, some_borders, other_borders)
                }
            });

            // Perform the resize
            let change_by = match direction {
                Dir::Left | Dir::Right => change_by.0,
                Dir::Down | Dir::Up => change_by.1,
            };

            if direction.is_horizontal() {
                let resizing: Vec<_> = [*pane_id]
                    .into_iter()
                    .chain(some_terminals)
                    .chain(other_terminals)
                    .collect();
                return self
                    .resize_horizontal(
                        pane_id,
                        &strategy,
                        change_by,
                        &resizing,
                        &neighbor_terminals,
                    )
                    .with_context(err_context);
            } else if strategy.resize_increase() && direction.is_vertical() {
                [*pane_id]
                    .iter()
                    .chain(&some_terminals)
                    .chain(&other_terminals)
                    .for_each(|pane| self.increase_pane_height(pane, change_by));
                neighbor_terminals
                    .iter()
                    .for_each(|pane| self.reduce_pane_height(pane, change_by));
            } else if strategy.resize_decrease() && direction.is_vertical() {
                [*pane_id]
                    .iter()
                    .chain(&some_terminals)
                    .chain(&other_terminals)
                    .for_each(|pane| self.reduce_pane_height(pane, change_by));
                neighbor_terminals
                    .iter()
                    .for_each(|pane| self.increase_pane_height(pane, change_by));
            } else {
                return Err(anyhow!(
                    "Don't know how to perform resize operation: '{strategy}'"
                ))
                .with_context(err_context);
            }

            // Update grid
            let mut pane_resizer = PaneResizer::new(self.panes.clone());
            if direction.is_horizontal() {
                pane_resizer
                    .layout(SplitDirection::Horizontal, self.display_area.cols)
                    .with_context(err_context)?;
            } else {
                pane_resizer
                    .layout(SplitDirection::Vertical, self.display_area.rows)
                    .with_context(err_context)?;
            }
        } else {
            // Get panes aligned at corners, so we can change their sizes manually afterwards
            let mut aligned_panes = [
                None, // right, below
                None, // left, below
                None, // right, above
                None, // left, above
            ];
            // For the borrow checker
            {
                // let panes = self.panes.borrow();
                let active_pane = self
                    .get_pane_geom(pane_id)
                    .with_context(|| no_pane_id(pane_id))
                    .with_context(err_context)?;

                for p_id in self.viewport_pane_ids_directly_below(pane_id) {
                    let pane = self
                        .get_pane_geom(&p_id)
                        .with_context(|| no_pane_id(&p_id))
                        .with_context(err_context)?;
                    if active_pane.x + active_pane.cols.as_usize() == pane.x {
                        // right aligned
                        aligned_panes[0] = Some(p_id);
                    } else if active_pane.x == pane.x + pane.cols.as_usize() {
                        // left aligned
                        aligned_panes[1] = Some(p_id);
                    }
                }
                for p_id in self.viewport_pane_ids_directly_above(pane_id) {
                    let pane = self
                        .get_pane_geom(&p_id)
                        .with_context(|| no_pane_id(&p_id))
                        .with_context(err_context)?;
                    if active_pane.x + active_pane.cols.as_usize() == pane.x {
                        // right aligned
                        aligned_panes[2] = Some(p_id);
                    } else if active_pane.x == pane.x + pane.cols.as_usize() {
                        // left aligned
                        aligned_panes[3] = Some(p_id);
                    }
                }
            }

            // Resize pane in every direction that fits
            let options = [
                (Dir::Right, Some(Dir::Down), Some(Dir::Left), 0),
                (Dir::Left, Some(Dir::Down), Some(Dir::Right), 1),
                (Dir::Right, Some(Dir::Up), Some(Dir::Left), 2),
                (Dir::Left, Some(Dir::Up), Some(Dir::Right), 3),
                (Dir::Right, None, None, 0),
                (Dir::Down, None, None, 0),
                (Dir::Left, None, None, 0),
                (Dir::Up, None, None, 0),
            ];

            let mut rounding_error = None;
            for (main_dir, sub_dir, adjust_dir, adjust_pane) in options {
                if let Some(sub_dir) = sub_dir {
                    let main_strategy = ResizeStrategy {
                        direction: Some(main_dir),
                        invert_on_boundaries: false,
                        ..strategy
                    };
                    let sub_strategy = ResizeStrategy {
                        direction: Some(sub_dir),
                        invert_on_boundaries: false,
                        ..strategy
                    };

                    // Try compound resizes first. The single-direction attempts below collect
                    // blockers only if no direction succeeds.
                    if self
                        .can_change_pane_size(pane_id, &main_strategy, change_by)
                        .unwrap_or(false)
                        && self
                            .can_change_pane_size(pane_id, &sub_strategy, change_by)
                            .unwrap_or(false)
                    {
                        match self.change_pane_size(pane_id, &main_strategy, change_by) {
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
                        if self
                            .change_pane_size(pane_id, &sub_strategy, change_by)
                            .with_context(err_context)?
                            && let Some(aligned_pane) = aligned_panes[adjust_pane]
                        {
                            match self.change_pane_size(
                                &aligned_pane,
                                &ResizeStrategy {
                                    direction: adjust_dir,
                                    invert_on_boundaries: false,
                                    resize: strategy.resize.invert(),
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
                } else {
                    let new_strategy = ResizeStrategy {
                        direction: Some(main_dir),
                        invert_on_boundaries: false,
                        ..strategy
                    };
                    match self.change_pane_size(pane_id, &new_strategy, change_by) {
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
            return Ok(false);
        }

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

    fn can_reduce_pane_width(&self, pane_id: &PaneId, reduce_by: f64) -> Result<bool> {
        let err_context =
            || format!("failed to determine if pane {pane_id:?} can reduce width by {reduce_by} %");

        let pane = self
            .get_pane_geom(pane_id)
            .with_context(|| no_pane_id(pane_id))
            .with_context(err_context)?;
        let current_fixed_cols = pane.cols.as_usize();
        let will_reduce_by = ((self.display_area.cols as f64 / 100.0) * reduce_by) as usize;
        if current_fixed_cols.saturating_sub(will_reduce_by) < MIN_TERMINAL_WIDTH {
            Ok(false)
        } else if let Some(cols) = pane.cols.as_percent() {
            Ok(cols - reduce_by >= RESIZE_PERCENT)
        } else {
            Ok(false)
        }
    }
    fn can_reduce_pane_height(&self, pane_id: &PaneId, reduce_by: f64) -> Result<bool> {
        let err_context = || {
            format!("failed to determine if pane {pane_id:?} can reduce height by {reduce_by} %")
        };

        let pane = self
            .get_pane_geom(pane_id)
            .with_context(|| no_pane_id(pane_id))
            .with_context(err_context)?;
        let min_terminal_height = if pane.is_stacked() {
            StackedPanes::new(self.panes.clone()).min_stack_height(pane_id)?
        } else {
            MIN_TERMINAL_HEIGHT
        };
        let current_fixed_rows = pane.rows.as_usize();
        let will_reduce_by = ((self.display_area.rows as f64 / 100.0) * reduce_by) as usize;
        if current_fixed_rows.saturating_sub(will_reduce_by) < min_terminal_height {
            Ok(false)
        } else if let Some(rows) = pane.rows.as_percent() {
            Ok(rows - reduce_by >= RESIZE_PERCENT)
        } else {
            Ok(false)
        }
    }

    fn reduce_pane_height(&mut self, id: &PaneId, percent: f64) {
        if self.can_reduce_pane_height(id, percent).unwrap_or(false) {
            let Some(current_pane_is_stacked) = self
                .panes
                .borrow()
                .get(id)
                .map(|p| p.current_geom().is_stacked())
            else {
                return;
            };
            if current_pane_is_stacked {
                let _ = StackedPanes::new(self.panes.clone()).reduce_stack_height(id, percent);
            } else {
                let mut panes = self.panes.borrow_mut();
                if let Some(terminal) = panes.get_mut(id) {
                    terminal.reduce_height(percent);
                }
            }
        }
    }
    fn increase_pane_height(&mut self, id: &PaneId, percent: f64) {
        let Some(current_pane_is_stacked) = self
            .panes
            .borrow()
            .get(id)
            .map(|p| p.current_geom().is_stacked())
        else {
            return;
        };
        if current_pane_is_stacked {
            let _ = StackedPanes::new(self.panes.clone()).increase_stack_height(id, percent);
        } else {
            let mut panes = self.panes.borrow_mut();
            if let Some(terminal) = panes.get_mut(id) {
                terminal.increase_height(percent);
            }
        }
    }
    /// Return a vector of [`PaneId`]s directly adjacent to the given [`PaneId`], if any.
    ///
    /// The vector is empty for example if the given pane (`id`) is at the boundary of the viewport
    /// already.
    fn pane_ids_directly_next_to(&self, id: &PaneId, direction: &Direction) -> Result<Vec<PaneId>> {
        let err_context = || format!("failed to find panes {direction} from pane {id:?}");

        let mut ids = vec![];
        let pane_geom_to_check = self
            .get_pane_geom(id)
            .with_context(|| no_pane_id(id))
            .with_context(err_context)?;

        let panes = self.panes.borrow();
        let mut seen = HashSet::new();
        for pid in panes.keys() {
            let pane = self
                .get_pane_geom(pid)
                .with_context(|| no_pane_id(pid))
                .with_context(err_context)?;
            if seen.contains(&pane) {
                continue;
            } else {
                seen.insert(pane);
            }
            if match direction {
                Direction::Left => (pane.x + pane.cols.as_usize()) == pane_geom_to_check.x,
                Direction::Down => {
                    pane.y == (pane_geom_to_check.y + pane_geom_to_check.rows.as_usize())
                },
                Direction::Up => (pane.y + pane.rows.as_usize()) == pane_geom_to_check.y,
                Direction::Right => {
                    pane.x == (pane_geom_to_check.x + pane_geom_to_check.cols.as_usize())
                },
            } {
                ids.push(*pid);
            }
        }

        Ok(ids)
    }

    /// Return a vector of [`PaneId`]s aligned with the given [`PaneId`] on the `direction` border.
    fn pane_ids_aligned_with(
        &self,
        pane_id: &PaneId,
        direction: &Direction,
    ) -> Result<Vec<PaneId>> {
        let err_context = || format!("failed to find panes aligned {direction} with {pane_id:?}");

        let pane_to_check = self
            .get_pane_geom(pane_id)
            .with_context(|| no_pane_id(pane_id))
            .with_context(err_context)?;
        let mut result = vec![];

        let panes = self.panes.borrow();
        let mut seen = HashSet::new();
        for pid in panes.keys() {
            let pane = self
                .get_pane_geom(pid)
                .with_context(|| no_pane_id(pid))
                .with_context(err_context)?;
            if seen.contains(&pane) || pid == pane_id {
                continue;
            } else {
                seen.insert(pane);
            }

            if match direction {
                Direction::Left => pane.x == pane_to_check.x,
                Direction::Down => {
                    (pane.y + pane.rows.as_usize())
                        == (pane_to_check.y + pane_to_check.rows.as_usize())
                },
                Direction::Up => pane.y == pane_to_check.y,
                Direction::Right => {
                    (pane.x + pane.cols.as_usize())
                        == (pane_to_check.x + pane_to_check.cols.as_usize())
                },
            } {
                result.push(*pid)
            }
        }
        Ok(result)
    }

    /// Searches for contiguous panes
    fn contiguous_panes_with_alignment(
        &self,
        id: &PaneId,
        border: &HashSet<usize>,
        alignment: &Direction,
        direction: &Direction,
    ) -> Result<BorderAndPaneIds> {
        let err_context = || {
            format!("failed to find contiguous panes {direction} from pane {id:?} with {alignment} alignment")
        };
        let input_error =
            anyhow!("Invalid combination of alignment ({alignment}) and direction ({direction})");

        let pane_to_check = self
            .get_pane_geom(id)
            .with_context(|| no_pane_id(id))
            .with_context(err_context)?;
        let mut result = vec![];
        let mut aligned_panes: Vec<_> = self
            .pane_ids_aligned_with(id, alignment)
            .map(|pane_ids| {
                pane_ids
                    .iter()
                    .filter_map(|p_id| self.get_pane_geom(p_id).map(|pane_geom| (*p_id, pane_geom)))
                    .collect()
            })
            .with_context(err_context)?;

        use Direction::Down as D;
        use Direction::Left as L;
        use Direction::Right as R;
        use Direction::Up as U;

        match (alignment, direction) {
            (&R, &U) | (&L, &U) => aligned_panes.sort_by_key(|(_, a)| Reverse(a.y)),
            (&R, &D) | (&L, &D) => aligned_panes.sort_by_key(|(_, a)| a.y),
            (&D, &L) | (&U, &L) => aligned_panes.sort_by_key(|(_, a)| Reverse(a.x)),
            (&D, &R) | (&U, &R) => aligned_panes.sort_by_key(|(_, a)| a.x),
            _ => return Err(input_error).with_context(err_context),
        };

        for (pid, pane) in aligned_panes {
            let pane_to_check = result
                .last()
                .map(|(_pid, pane)| pane)
                .unwrap_or(&pane_to_check);
            if match (alignment, direction) {
                (&R, &U) | (&L, &U) => (pane.y + pane.rows.as_usize()) == pane_to_check.y,
                (&R, &D) | (&L, &D) => pane.y == (pane_to_check.y + pane_to_check.rows.as_usize()),
                (&D, &L) | (&U, &L) => (pane.x + pane.cols.as_usize()) == pane_to_check.x,
                (&D, &R) | (&U, &R) => pane.x == (pane_to_check.x + pane_to_check.cols.as_usize()),
                _ => return Err(input_error).with_context(err_context),
            } {
                result.push((pid, pane));
            }
        }

        let mut resize_border = match *direction {
            L => 0,
            D => self.viewport.y + self.viewport.rows,
            U => 0,
            R => self.viewport.x + self.viewport.cols,
        };

        for (_, pane) in &result {
            let pane_boundary = match *direction {
                L => pane.x + pane.cols.as_usize(),
                D => pane.y,
                U => pane.y + pane.rows.as_usize(),
                R => pane.x,
            };
            if border.get(&pane_boundary).is_some() {
                match direction {
                    &R | &D => {
                        if pane_boundary < resize_border {
                            resize_border = pane_boundary
                        }
                    },
                    &L | &U => {
                        if pane_boundary > resize_border {
                            resize_border = pane_boundary
                        }
                    },
                }
            }
        }
        result.retain(|(_pid, pane)| match *direction {
            L => pane.x >= resize_border,
            D => (pane.y + pane.rows.as_usize()) <= resize_border,
            U => pane.y >= resize_border,
            R => (pane.x + pane.cols.as_usize()) <= resize_border,
        });

        let resize_border = if result.is_empty() {
            match *direction {
                L => pane_to_check.x,
                D => pane_to_check.y + pane_to_check.rows.as_usize(),
                U => pane_to_check.y,
                R => pane_to_check.x + pane_to_check.cols.as_usize(),
            }
        } else {
            resize_border
        };
        let pane_ids: Vec<PaneId> = result.iter().map(|(pid, _t)| *pid).collect();

        Ok((resize_border, pane_ids))
    }

    fn pane_is_between_vertical_borders(
        &self,
        id: &PaneId,
        left_border_x: usize,
        right_border_x: usize,
    ) -> bool {
        self.get_pane_geom(id).is_some_and(|pane| {
            pane.x >= left_border_x && pane.x + pane.cols.as_usize() <= right_border_x
        })
    }

    fn pane_is_between_horizontal_borders(
        &self,
        id: &PaneId,
        top_border_y: usize,
        bottom_border_y: usize,
    ) -> bool {
        self.get_pane_geom(id).is_some_and(|pane| {
            pane.y >= top_border_y && pane.y + pane.rows.as_usize() <= bottom_border_y
        })
    }

    fn viewport_pane_ids_directly_above(&self, pane_id: &PaneId) -> Vec<PaneId> {
        self.pane_ids_directly_next_to(pane_id, &Direction::Up)
            .unwrap_or_default()
            .into_iter()
            .filter(|id| self.is_inside_viewport(id))
            .collect()
    }

    fn viewport_pane_ids_directly_below(&self, pane_id: &PaneId) -> Vec<PaneId> {
        self.pane_ids_directly_next_to(pane_id, &Direction::Down)
            .unwrap_or_default()
            .into_iter()
            .filter(|id| self.is_inside_viewport(id))
            .collect()
    }

    fn is_inside_viewport(&self, pane_id: &PaneId) -> bool {
        self.panes
            .borrow()
            .get(pane_id)
            .map(|pane| is_inside_viewport(&self.viewport, &**pane))
            .unwrap_or(false)
    }

    /// The selectable panes in focus-cycling order: top-to-bottom, then left-to-right.
    fn sorted_selectable_pane_ids(&self) -> Vec<PaneId> {
        let panes = self.panes.borrow();
        let mut panes: Vec<(&PaneId, &&mut G)> =
            panes.iter().filter(|(_, p)| p.selectable()).collect();
        panes.sort_by(|(_a_id, a_pane), (_b_id, b_pane)| {
            if a_pane.y() == b_pane.y() {
                a_pane.x().cmp(&b_pane.x())
            } else {
                a_pane.y().cmp(&b_pane.y())
            }
        });
        panes.iter().map(|(id, _)| **id).collect()
    }

    pub fn is_last_selectable_pane_id(&self, pane_id: &PaneId) -> bool {
        self.sorted_selectable_pane_ids().last() == Some(pane_id)
    }

    pub fn is_first_selectable_pane_id(&self, pane_id: &PaneId) -> bool {
        self.sorted_selectable_pane_ids().first() == Some(pane_id)
    }

    /// The selectable pane after `current_pane_id` in grid order, wrapping to the first; `None`
    /// when the pane is not a selectable pane of this grid.
    pub fn next_selectable_pane_id(&self, current_pane_id: &PaneId) -> Option<PaneId> {
        let panes = self.sorted_selectable_pane_ids();
        let current_position = panes.iter().position(|id| id == current_pane_id)?;
        panes
            .get(current_position + 1)
            .or_else(|| panes.first())
            .copied()
    }

    /// The selectable pane before `current_pane_id` in grid order, wrapping to the last; `None`
    /// when the pane is not a selectable pane of this grid.
    pub fn previous_selectable_pane_id(&self, current_pane_id: &PaneId) -> Option<PaneId> {
        let panes = self.sorted_selectable_pane_ids();
        let current_position = panes.iter().position(|id| id == current_pane_id)?;
        if current_position == 0 {
            panes.last().copied()
        } else {
            panes.get(current_position - 1).copied()
        }
    }

    pub fn next_selectable_pane_id_to_the_left(&self, current_pane_id: &PaneId) -> Option<PaneId> {
        let panes = self.panes.borrow();
        let current_pane = panes.get(current_pane_id)?;
        let panes: Vec<(PaneId, &&mut G)> = panes
            .iter()
            .filter(|(_, p)| p.selectable())
            .map(|(p_id, p)| (*p_id, p))
            .collect();
        let next_pane = panes
            .iter()
            .enumerate()
            .filter(|(_, (_, c))| {
                c.is_directly_left_of(current_pane.current_geom())
                    && c.horizontally_overlaps_with(current_pane.current_geom())
            })
            .max_by_key(|(_, (_, c))| c.active_at())
            .map(|(_, (_, pane))| pane);
        let next_pane_is_stacked = next_pane
            .map(|p| p.current_geom().is_stacked())
            .unwrap_or(false);
        if next_pane_is_stacked && let Some(next_pane_id) = next_pane.map(|p| p.pid()) {
            return StackedPanes::new(self.panes.clone()).flexible_pane_id_in_stack(&next_pane_id);
        }
        next_pane.map(|p| p.pid())
    }
    pub fn progress_stack_up_if_in_stack(
        &mut self,
        source_pane_id: &PaneId,
        rendered_spans: bool,
    ) -> Option<PaneId> {
        let destination_pane_id_in_stack = {
            let panes = self.panes.borrow();
            let source_pane = panes.get(source_pane_id)?;
            let pane_list: Vec<(PaneId, &&mut G)> = panes
                .iter()
                .filter(|(_, p)| p.selectable())
                .map(|(p_id, p)| (*p_id, p))
                .collect();

            pane_list
                .iter()
                .enumerate()
                .filter(|(_, (_, c))| {
                    let overlaps = if rendered_spans {
                        let source = source_pane.render_geom();
                        let candidate = c.render_geom();
                        source.x < candidate.x + candidate.cols.as_usize()
                            && candidate.x < source.x + source.cols.as_usize()
                    } else {
                        c.vertically_overlaps_with(source_pane.current_geom())
                    };
                    c.is_directly_above(source_pane.current_geom())
                        && overlaps
                        && c.current_geom().is_stacked()
                })
                .max_by_key(|(_, (_, c))| c.active_at())
                .map(|(_, (pid, _))| pid)
                .copied()
        };

        match destination_pane_id_in_stack {
            Some(destination_pane_id) => {
                StackedPanes::new(self.panes.clone())
                    .move_up(source_pane_id, &destination_pane_id)
                    .ok()?;
                Some(destination_pane_id)
            },
            None => None,
        }
    }
    pub fn progress_stack_down_if_in_stack(
        &mut self,
        source_pane_id: &PaneId,
        rendered_spans: bool,
    ) -> Option<PaneId> {
        let destination_pane_id_in_stack = {
            let panes = self.panes.borrow();
            let source_pane = panes.get(source_pane_id)?;
            let pane_list: Vec<(PaneId, &&mut G)> = panes
                .iter()
                .filter(|(_, p)| p.selectable())
                .map(|(p_id, p)| (*p_id, p))
                .collect();

            pane_list
                .iter()
                .enumerate()
                .filter(|(_, (_, c))| {
                    let overlaps = if rendered_spans {
                        let source = source_pane.render_geom();
                        let candidate = c.render_geom();
                        source.x < candidate.x + candidate.cols.as_usize()
                            && candidate.x < source.x + source.cols.as_usize()
                    } else {
                        c.vertically_overlaps_with(source_pane.current_geom())
                    };
                    c.is_directly_below(source_pane.current_geom())
                        && overlaps
                        && c.current_geom().is_stacked()
                })
                .max_by_key(|(_, (_, c))| c.active_at())
                .map(|(_, (pid, _))| pid)
                .copied()
        };

        match destination_pane_id_in_stack {
            Some(destination_pane_id) => {
                StackedPanes::new(self.panes.clone())
                    .move_down(source_pane_id, &destination_pane_id)
                    .ok()?;
                Some(destination_pane_id)
            },
            None => None,
        }
    }
    pub fn next_selectable_pane_id_below(
        &self,
        current_pane_id: &PaneId,
        include_panes_in_stack: bool,
        rendered_spans: bool,
    ) -> Option<PaneId> {
        let panes = self.panes.borrow();
        let current_pane = panes.get(current_pane_id)?;
        let panes: Vec<(PaneId, &&mut G)> = panes
            .iter()
            .filter(|(_, p)| p.selectable())
            .map(|(p_id, p)| (*p_id, p))
            .collect();

        panes
            .iter()
            .enumerate()
            .filter(|(_, (_, c))| {
                let overlaps = if rendered_spans {
                    let current = current_pane.render_geom();
                    let candidate = c.render_geom();
                    current.x < candidate.x + candidate.cols.as_usize()
                        && candidate.x < current.x + current.cols.as_usize()
                } else {
                    c.vertically_overlaps_with(current_pane.current_geom())
                };
                if include_panes_in_stack {
                    c.is_directly_below(current_pane.current_geom()) && overlaps
                } else {
                    c.is_directly_below(current_pane.current_geom())
                        && overlaps
                        && !c.current_geom().is_stacked()
                }
            })
            .max_by_key(|(_, (_, c))| c.active_at())
            .map(|(_, (pid, _))| pid)
            .copied()
    }
    pub fn pane_id_on_edge(&self, direction: Direction) -> Option<PaneId> {
        let panes = self.panes.borrow();
        let panes: Vec<(PaneId, &&mut G)> = panes
            .iter()
            .filter(|(_, p)| p.selectable())
            .map(|(p_id, p)| (*p_id, p))
            .collect();

        panes
            .iter()
            .enumerate()
            .max_by(|(_, (_, a)), (_, (_, b))| match direction {
                Direction::Left => {
                    let x_comparison = a.x().cmp(&b.x());
                    match x_comparison {
                        Ordering::Equal => a.active_at().cmp(&b.active_at()),
                        _ => x_comparison,
                    }
                },
                Direction::Right => {
                    let x_comparison = b.x().cmp(&a.x());
                    match x_comparison {
                        Ordering::Equal => a.active_at().cmp(&b.active_at()),
                        _ => x_comparison,
                    }
                },
                Direction::Up => {
                    let y_comparison = a.y().cmp(&b.y());
                    match y_comparison {
                        Ordering::Equal => a.active_at().cmp(&b.active_at()),
                        _ => y_comparison,
                    }
                },
                Direction::Down => {
                    let y_comparison = b.y().cmp(&a.y());
                    match y_comparison {
                        Ordering::Equal => a.active_at().cmp(&b.active_at()),
                        _ => y_comparison,
                    }
                },
            })
            .map(|(_, (pid, _))| pid)
            .copied()
    }
    pub fn next_selectable_pane_id_above(
        &self,
        current_pane_id: &PaneId,
        include_panes_in_stack: bool,
        rendered_spans: bool,
    ) -> Option<PaneId> {
        let panes = self.panes.borrow();
        let current_pane = panes.get(current_pane_id)?;
        let panes: Vec<(PaneId, &&mut G)> = panes
            .iter()
            .filter(|(_, p)| p.selectable())
            .map(|(p_id, p)| (*p_id, p))
            .collect();

        panes
            .iter()
            .enumerate()
            .filter(|(_, (_, c))| {
                let overlaps = if rendered_spans {
                    let current = current_pane.render_geom();
                    let candidate = c.render_geom();
                    current.x < candidate.x + candidate.cols.as_usize()
                        && candidate.x < current.x + current.cols.as_usize()
                } else {
                    c.vertically_overlaps_with(current_pane.current_geom())
                };
                if include_panes_in_stack {
                    c.is_directly_above(current_pane.current_geom()) && overlaps
                } else {
                    c.is_directly_above(current_pane.current_geom())
                        && overlaps
                        && !c.current_geom().is_stacked()
                }
            })
            .max_by_key(|(_, (_, c))| c.active_at())
            .map(|(_, (pid, _))| pid)
            .copied()
    }
    pub fn next_selectable_pane_id_to_the_right(&self, current_pane_id: &PaneId) -> Option<PaneId> {
        let panes = self.panes.borrow();
        let current_pane = panes.get(current_pane_id)?;
        let panes: Vec<(PaneId, &&mut G)> = panes
            .iter()
            .filter(|(_, p)| p.selectable())
            .map(|(p_id, p)| (*p_id, p))
            .collect();
        let next_pane = panes
            .iter()
            .enumerate()
            .filter(|(_, (_, c))| {
                c.is_directly_right_of(current_pane.current_geom())
                    && c.horizontally_overlaps_with(current_pane.current_geom())
            })
            .max_by_key(|(_, (_, c))| c.active_at())
            .map(|(_, (_pid, pane))| pane)
            .copied();
        let next_pane_is_stacked = next_pane
            .map(|p| p.current_geom().is_stacked())
            .unwrap_or(false);
        if next_pane_is_stacked && let Some(next_pane_id) = next_pane.map(|p| p.pid()) {
            return StackedPanes::new(self.panes.clone()).flexible_pane_id_in_stack(&next_pane_id);
        }
        next_pane.map(|p| p.pid())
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
    fn panes_to_the_left_between_aligning_borders(
        &self,
        id: PaneId,
    ) -> Result<Option<Vec<PaneId>>> {
        let panes = self.panes.borrow();
        if let Some(pane) = panes.get(&id) {
            let upper_close_border = pane.y();
            let lower_close_border = pane.y() + pane.rows();

            let panes_to_the_left = self.pane_ids_directly_next_to(&id, &Direction::Left)?;
            let mut selectable_panes: Vec<_> = panes_to_the_left
                .into_iter()
                .filter(|pid| panes.get(pid).is_some_and(|p| p.selectable()))
                .collect();
            let pane_borders_to_the_left = self.horizontal_borders(&selectable_panes);
            if pane_borders_to_the_left.contains(&upper_close_border)
                && pane_borders_to_the_left.contains(&lower_close_border)
            {
                selectable_panes.retain(|t| {
                    self.pane_is_between_horizontal_borders(
                        t,
                        upper_close_border,
                        lower_close_border,
                    )
                });
                return Ok(Some(selectable_panes));
            }
        }
        Ok(None)
    }
    fn panes_to_the_right_between_aligning_borders(
        &self,
        id: PaneId,
    ) -> Result<Option<Vec<PaneId>>> {
        let panes = self.panes.borrow();
        if let Some(pane) = panes.get(&id) {
            let upper_close_border = pane.y();
            let lower_close_border = pane.y() + pane.rows();

            let panes_to_the_right = self.pane_ids_directly_next_to(&id, &Direction::Right)?;
            let mut selectable_panes: Vec<_> = panes_to_the_right
                .into_iter()
                .filter(|pid| panes.get(pid).is_some_and(|p| p.selectable()))
                .collect();
            let pane_borders_to_the_right = self.horizontal_borders(&selectable_panes);
            if pane_borders_to_the_right.contains(&upper_close_border)
                && pane_borders_to_the_right.contains(&lower_close_border)
            {
                selectable_panes.retain(|t| {
                    self.pane_is_between_horizontal_borders(
                        t,
                        upper_close_border,
                        lower_close_border,
                    )
                });
                return Ok(Some(selectable_panes));
            }
        }
        Ok(None)
    }
    fn panes_above_between_aligning_borders(&self, id: PaneId) -> Result<Option<Vec<PaneId>>> {
        let panes = self.panes.borrow();
        if let Some(pane) = panes.get(&id) {
            let left_close_border = pane.x();
            let right_close_border = pane.x() + pane.cols();

            let panes_above = self.pane_ids_directly_next_to(&id, &Direction::Up)?;
            let mut selectable_panes: Vec<_> = panes_above
                .into_iter()
                .filter(|pid| panes.get(pid).is_some_and(|p| p.selectable()))
                .collect();
            let pane_borders_above = self.vertical_borders(&selectable_panes);
            if pane_borders_above.contains(&left_close_border)
                && pane_borders_above.contains(&right_close_border)
            {
                selectable_panes.retain(|t| {
                    self.pane_is_between_vertical_borders(t, left_close_border, right_close_border)
                });
                return Ok(Some(selectable_panes));
            }
        }
        Ok(None)
    }
    fn panes_below_between_aligning_borders(&self, id: PaneId) -> Result<Option<Vec<PaneId>>> {
        let panes = self.panes.borrow();
        if let Some(pane) = panes.get(&id) {
            let left_close_border = pane.x();
            let right_close_border = pane.x() + pane.cols();

            let panes_below = self.pane_ids_directly_next_to(&id, &Direction::Down)?;
            let mut selectable_panes: Vec<_> = panes_below
                .into_iter()
                .filter(|pid| panes.get(pid).map(|p| p.selectable()).unwrap_or(false))
                .collect();
            let pane_borders_below = self.vertical_borders(&selectable_panes);
            if pane_borders_below.contains(&left_close_border)
                && pane_borders_below.contains(&right_close_border)
            {
                selectable_panes.retain(|t| {
                    self.pane_is_between_vertical_borders(t, left_close_border, right_close_border)
                });
                return Ok(Some(selectable_panes));
            }
        }
        Ok(None)
    }
    /// The panes on each side of `id` that span exactly its side, and the direction in which they
    /// would grow over it, in order of preference.
    fn find_panes_to_grow(&self, id: PaneId) -> Result<Vec<(Vec<PaneId>, SplitDirection)>> {
        use SplitDirection::{Horizontal, Vertical};
        Ok([
            (
                self.panes_to_the_left_between_aligning_borders(id)?,
                Horizontal,
            ),
            (
                self.panes_to_the_right_between_aligning_borders(id)?,
                Horizontal,
            ),
            (self.panes_above_between_aligning_borders(id)?, Vertical),
            (self.panes_below_between_aligning_borders(id)?, Vertical),
        ]
        .into_iter()
        .filter_map(|(panes, direction)| Some((panes?, direction)))
        .collect())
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
        let display = Size {
            cols: self.display_area.cols,
            rows: self.display_area.rows,
        };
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
        let flexible_pane_in_stack: Vec<(&PaneId, &&mut G)> = panes
            .iter()
            .filter(|(_, p)| p.selectable() && p.current_geom().is_expanded_in_stack())
            .collect();
        flexible_pane_in_stack
            .iter()
            .any(|(_p_id, p)| p.current_geom().rows.as_usize() > MIN_TERMINAL_HEIGHT)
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
    fn pane_ids_have_the_same_y(&self, pane_ids: &[PaneId]) -> bool {
        let panes = self.panes.borrow();
        let mut pane_y = None;
        let mut panes_all_have_the_same_y = true;
        for p_id in pane_ids {
            if let Some(pane) = panes.get(p_id) {
                match pane_y {
                    Some(pane_y) => {
                        if pane_y != pane.position_and_size().y {
                            panes_all_have_the_same_y = false;
                        }
                    },
                    None => {
                        pane_y = Some(pane.position_and_size().y);
                    },
                }
            }
        }
        panes_all_have_the_same_y
    }
    fn group_panes_by_highest_y(&self, pane_ids: &[PaneId]) -> (Vec<PaneId>, Vec<PaneId>) {
        // returns (left to right)
        // 1. panes with the highest y (geometrically closer to the bottom)
        // 2. if there are panes left, returns them as the second group
        let panes = self.panes.borrow();
        let mut highest_pane_y = 0;
        let mut first_group = vec![];
        let mut second_group = vec![];
        for p_id in pane_ids {
            if let Some(pane) = panes.get(p_id) {
                let pane_geom = pane.position_and_size();
                let previous_highest_y = highest_pane_y;
                highest_pane_y = std::cmp::max(pane_geom.y, highest_pane_y);
                if previous_highest_y != highest_pane_y {
                    second_group.append(&mut first_group);
                }
                if pane_geom.y == highest_pane_y {
                    first_group.push(*p_id);
                } else {
                    second_group.push(*p_id);
                }
            }
        }
        (first_group, second_group)
    }
    fn group_panes_by_highest_x(&self, pane_ids: &[PaneId]) -> (Vec<PaneId>, Vec<PaneId>) {
        // returns (left to right)
        // 1. panes with the highest x (geometrically closer to the left)
        // 2. if there are panes remaining, returns them as the second group
        let panes = self.panes.borrow();
        let mut highest_pane_x = 0;
        let mut first_group = vec![];
        let mut second_group = vec![];
        for p_id in pane_ids {
            if let Some(pane) = panes.get(p_id) {
                let pane_geom = pane.position_and_size();
                let previous_highest_x = highest_pane_x;
                highest_pane_x = std::cmp::max(pane_geom.x, highest_pane_x);
                if previous_highest_x != highest_pane_x {
                    second_group.append(&mut first_group);
                }
                if pane_geom.x == highest_pane_x {
                    first_group.push(*p_id);
                } else {
                    second_group.push(*p_id);
                }
            }
        }
        (first_group, second_group)
    }
    fn group_panes_by_lowest_rows(&self, pane_ids: &[PaneId]) -> (Vec<PaneId>, Vec<PaneId>) {
        // returns (left to right)
        // 1. panes with the lowest rows
        // 2. if there are panes left, returns them as the second group
        // we expect all given panes here to have the same y
        let panes = self.panes.borrow();
        let mut lowest_row_count = None;
        let mut first_group = vec![];
        let mut second_group = vec![];
        for p_id in pane_ids {
            if let Some(pane) = panes.get(p_id) {
                let pane_geom = pane.position_and_size();
                let previous_lowest_row_count =
                    lowest_row_count.unwrap_or_else(|| pane_geom.rows.as_usize());
                lowest_row_count = Some(std::cmp::min(
                    pane_geom.rows.as_usize(),
                    lowest_row_count.unwrap_or_else(|| pane_geom.rows.as_usize()),
                ));
                if Some(previous_lowest_row_count) != lowest_row_count {
                    second_group.append(&mut first_group);
                }
                if Some(pane_geom.rows.as_usize()) == lowest_row_count {
                    first_group.push(*p_id);
                } else {
                    second_group.push(*p_id);
                }
            }
        }
        (first_group, second_group)
    }
    fn group_panes_by_lowest_cols(&self, pane_ids: &[PaneId]) -> (Vec<PaneId>, Vec<PaneId>) {
        // returns (left to right)
        // 1. panes with the lowest cols
        // 2. if there are panes left, returns them as the second group
        // we expect all given panes here to have the same x
        let panes = self.panes.borrow();
        let mut lowest_col_count = None;
        let mut first_group = vec![];
        let mut second_group = vec![];
        for p_id in pane_ids {
            if let Some(pane) = panes.get(p_id) {
                let pane_geom = pane.position_and_size();
                let previous_lowest_col_count =
                    lowest_col_count.unwrap_or_else(|| pane_geom.cols.as_usize());
                lowest_col_count = Some(std::cmp::min(
                    pane_geom.cols.as_usize(),
                    lowest_col_count.unwrap_or_else(|| pane_geom.cols.as_usize()),
                ));
                if Some(previous_lowest_col_count) != lowest_col_count {
                    second_group.append(&mut first_group);
                }
                if Some(pane_geom.cols.as_usize()) == lowest_col_count {
                    first_group.push(*p_id);
                } else {
                    second_group.push(*p_id);
                }
            }
        }
        (first_group, second_group)
    }
    fn pane_ids_have_the_same_x(&self, pane_ids: &[PaneId]) -> bool {
        let panes = self.panes.borrow();
        let mut pane_x = None;
        let mut panes_all_have_the_same_x = true;
        for p_id in pane_ids {
            if let Some(pane) = panes.get(p_id) {
                match pane_x {
                    Some(pane_x) => {
                        if pane_x != pane.position_and_size().x {
                            panes_all_have_the_same_x = false;
                        }
                    },
                    None => {
                        pane_x = Some(pane.position_and_size().x);
                    },
                }
            }
        }
        panes_all_have_the_same_x
    }
    fn pane_ids_have_the_same_height(&self, pane_ids: &[PaneId]) -> bool {
        let panes = self.panes.borrow();
        let mut pane_height = None;
        let mut panes_all_have_the_same_height = true;
        for p_id in pane_ids {
            if let Some(pane) = panes.get(p_id) {
                match pane_height {
                    Some(pane_height) => {
                        if pane_height != pane.position_and_size().rows.as_usize() {
                            panes_all_have_the_same_height = false;
                        }
                    },
                    None => {
                        pane_height = Some(pane.position_and_size().rows.as_usize());
                    },
                }
            }
        }
        panes_all_have_the_same_height
    }
    fn pane_ids_have_the_same_width(&self, pane_ids: &[PaneId]) -> bool {
        let panes = self.panes.borrow();
        let mut pane_width = None;
        let mut panes_all_have_the_same_width = true;
        for p_id in pane_ids {
            if let Some(pane) = panes.get(p_id) {
                match pane_width {
                    Some(pane_width) => {
                        if pane_width != pane.position_and_size().cols.as_usize() {
                            panes_all_have_the_same_width = false;
                        }
                    },
                    None => {
                        pane_width = Some(pane.position_and_size().cols.as_usize());
                    },
                }
            }
        }
        panes_all_have_the_same_width
    }
    pub fn direct_neighboring_pane_ids_above(&self, root_pane_id: &PaneId) -> Vec<PaneId> {
        // here we look for panes that are directly above the provided root pane but that do not
        // exceed its vertical borders (x and x + cols)
        let Some(root_pane_geom) = self.get_pane_geom(root_pane_id) else {
            log::error!("Could nto find root pane geom");
            return vec![];
        };
        let Some(neighbor_pane_ids) = self.neighbor_pane_ids(root_pane_id, Direction::Up).ok()
        else {
            log::error!("Could not find neighbor pane ids above");
            return vec![];
        };
        let neighbor_pane_ids = neighbor_pane_ids
            .iter()
            .filter(|pane_id| {
                self.pane_is_between_vertical_borders(
                    pane_id,
                    root_pane_geom.x,
                    root_pane_geom.x + root_pane_geom.cols.as_usize(),
                )
            })
            .copied()
            .collect::<Vec<_>>();
        // we only want to return these if they cover the entire vertical surface of the root pane id
        // (as in - one of the panes contains its x and one of the panes contains its x + cols)
        let mut boundaries_of_pane_ids = vec![];
        for p_id in &neighbor_pane_ids {
            let mut vertical_boundaries_of_pane = self.get_vertical_boundaries_of_pane(p_id);
            boundaries_of_pane_ids.append(&mut vertical_boundaries_of_pane);
        }
        if boundaries_of_pane_ids.contains(&root_pane_geom.x)
            && boundaries_of_pane_ids.contains(&(root_pane_geom.x + root_pane_geom.cols.as_usize()))
        {
            neighbor_pane_ids
        } else {
            vec![]
        }
    }
    fn get_vertical_boundaries_of_pane(&self, pane_id: &PaneId) -> Vec<usize> {
        let Some(geom_of_pane) = self.get_pane_geom(pane_id) else {
            log::error!("Could not find geom of pawne");
            return vec![];
        };
        vec![
            geom_of_pane.x,
            geom_of_pane.x + geom_of_pane.cols.as_usize(),
        ]
    }
    fn get_horizontal_boundaries_of_pane(&self, pane_id: &PaneId) -> Vec<usize> {
        let Some(geom_of_pane) = self.get_pane_geom(pane_id) else {
            log::error!("Could not find geom of pawne");
            return vec![];
        };
        vec![
            geom_of_pane.y,
            geom_of_pane.y + geom_of_pane.rows.as_usize(),
        ]
    }
    fn fill_geom_holes(
        &mut self,
        pane_ids_to_expand: &[PaneId],
        holes: &[PaneId],
        direction: Direction,
    ) -> Result<()> {
        // Expand across the holes on one axis, squeezing the holes in `direction` on the other.
        // Selection and expansion both use the original geometry snapshots, including when a
        // trailing hole writes to a pane that an earlier hole already expanded.
        let err_context = || format!("Failed to fill geometry holes {direction:?}");
        let collect_geoms = |ids: &[PaneId]| -> Result<Vec<(PaneId, PaneGeom)>> {
            let panes = self.panes.borrow();
            ids.iter()
                .map(|id| {
                    let pane = panes.get(id).with_context(err_context)?;
                    Ok((*id, pane.position_and_size()))
                })
                .collect()
        };
        let mut panes_to_expand = collect_geoms(pane_ids_to_expand)?;
        let mut hole_panes = collect_geoms(holes)?;
        let position = |geom: &PaneGeom| match direction {
            Direction::Up | Direction::Down => geom.x,
            Direction::Left | Direction::Right => geom.y,
        };
        panes_to_expand.sort_by_key(|(_, geom)| position(geom));
        hole_panes.sort_by_key(|(_, geom)| position(geom));
        let fill_hole = |pane_id: PaneId,
                         mut pane_geom: PaneGeom,
                         hole_id: PaneId,
                         mut hole_geom: PaneGeom,
                         trailing: bool|
         -> Result<()> {
            match direction {
                Direction::Up | Direction::Down => {
                    pane_geom.cols.increase_inner(hole_geom.cols.as_usize());
                    if !trailing {
                        pane_geom.x = hole_geom.x;
                    }
                    hole_geom
                        .rows
                        .reduce_by(
                            pane_geom.rows.as_percent().with_context(err_context)?,
                            pane_geom.rows.as_usize(),
                        )
                        .with_context(err_context)
                        .non_fatal();
                    if direction == Direction::Down {
                        hole_geom.y += pane_geom.rows.as_usize();
                    }
                },
                Direction::Left | Direction::Right => {
                    pane_geom.rows.increase_inner(hole_geom.rows.as_usize());
                    if !trailing {
                        pane_geom.y = hole_geom.y;
                    }
                    hole_geom
                        .cols
                        .reduce_by(
                            pane_geom.cols.as_percent().with_context(err_context)?,
                            pane_geom.cols.as_usize(),
                        )
                        .with_context(err_context)
                        .non_fatal();
                    if direction == Direction::Right {
                        hole_geom.x += pane_geom.cols.as_usize();
                    }
                },
            }
            self.panes
                .borrow_mut()
                .get_mut(&pane_id)
                .with_context(err_context)?
                .set_geom(pane_geom);
            self.panes
                .borrow_mut()
                .get_mut(&hole_id)
                .with_context(err_context)?
                .set_geom(hole_geom);
            Ok(())
        };
        let mut uncovered_hole = None;
        for (hole_id, hole_geom) in hole_panes {
            let Some(&(pane_id, pane_geom)) = panes_to_expand
                .iter()
                .find(|(_, geom)| position(geom) >= position(&hole_geom))
            else {
                // Preserve the deferred last-hole fallback and its write order.
                uncovered_hole = Some((hole_id, hole_geom));
                continue;
            };
            fill_hole(pane_id, pane_geom, hole_id, hole_geom, false)?;
        }
        if let Some((hole_id, hole_geom)) = uncovered_hole {
            let &(pane_id, pane_geom) = panes_to_expand.last().with_context(err_context)?;
            fill_hole(pane_id, pane_geom, hole_id, hole_geom, true)?;
        }
        Ok(())
    }
    pub fn stack_pane_up(&mut self, pane_id: &PaneId) -> Option<Vec<PaneId>> {
        let mut neighboring_pane_ids_above = self.direct_neighboring_pane_ids_above(pane_id);
        if !self.pane_ids_are_all_selectable(&neighboring_pane_ids_above) {
            return None;
        }
        if !self.pane_ids_have_the_same_y(&neighboring_pane_ids_above) {
            let (panes_with_highest_y, leftover_panes) =
                self.group_panes_by_highest_y(&neighboring_pane_ids_above);
            if let Err(e) =
                self.fill_geom_holes(&panes_with_highest_y, &leftover_panes, Direction::Up)
            {
                log::error!("Failed to fill_geom_holes_horizontally upwards: {}", e);
                return None;
            }
            neighboring_pane_ids_above = panes_with_highest_y;
        }
        StackedPanes::new(self.panes.clone())
            .combine_vertically_aligned_panes_to_stack(pane_id, neighboring_pane_ids_above)
            .non_fatal();
        StackedPanes::new(self.panes.clone())
            .expand_pane(pane_id)
            .non_fatal();
        Some(vec![*pane_id])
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
    pub fn direct_neighboring_pane_ids_below(&self, root_pane_id: &PaneId) -> Vec<PaneId> {
        // here we look for panes that are directly below the provided root pane but that do not
        // exceed its vertical borders (x and x + cols)
        let Some(root_pane_geom) = self.get_pane_geom(root_pane_id) else {
            log::error!("Could nto find root pane geom");
            return vec![];
        };
        let Some(neighbor_pane_ids) = self.neighbor_pane_ids(root_pane_id, Direction::Down).ok()
        else {
            log::error!("Could not find neighbor pane ids above");
            return vec![];
        };
        let neighbor_pane_ids = neighbor_pane_ids
            .iter()
            .filter(|pane_id| {
                self.pane_is_between_vertical_borders(
                    pane_id,
                    root_pane_geom.x,
                    root_pane_geom.x + root_pane_geom.cols.as_usize(),
                )
            })
            .copied()
            .collect::<Vec<_>>();
        // we only want to return these if they cover the entire vertical surface of the root pane id
        // (as in - one of the panes contains its x and one of the panes contains its x + cols)
        let mut boundaries_of_pane_ids = vec![];
        for p_id in &neighbor_pane_ids {
            let mut vertical_boundaries_of_pane = self.get_vertical_boundaries_of_pane(p_id);
            boundaries_of_pane_ids.append(&mut vertical_boundaries_of_pane);
        }
        if boundaries_of_pane_ids.contains(&root_pane_geom.x)
            && boundaries_of_pane_ids.contains(&(root_pane_geom.x + root_pane_geom.cols.as_usize()))
        {
            neighbor_pane_ids
        } else {
            vec![]
        }
    }
    pub fn stack_pane_down(&mut self, pane_id: &PaneId) -> Option<Vec<PaneId>> {
        let mut neighboring_pane_ids_below = self.direct_neighboring_pane_ids_below(pane_id);
        if !self.pane_ids_are_all_selectable(&neighboring_pane_ids_below) {
            return None;
        }
        if !self.pane_ids_have_the_same_height(&neighboring_pane_ids_below) {
            let (panes_with_lowest_rows, leftover_panes) =
                self.group_panes_by_lowest_rows(&neighboring_pane_ids_below);
            if let Err(e) =
                self.fill_geom_holes(&panes_with_lowest_rows, &leftover_panes, Direction::Down)
            {
                log::error!("Failed to fill_geom_holes_horizontally downwards: {}", e);
                return None;
            }
            neighboring_pane_ids_below = panes_with_lowest_rows;
        }
        StackedPanes::new(self.panes.clone())
            .combine_vertically_aligned_panes_to_stack(pane_id, neighboring_pane_ids_below)
            .non_fatal();
        StackedPanes::new(self.panes.clone())
            .expand_pane(pane_id)
            .non_fatal();
        Some(vec![*pane_id])
    }
    pub fn direct_neighboring_pane_ids_to_the_left(&self, root_pane_id: &PaneId) -> Vec<PaneId> {
        // here we look for panes that are directly to the left the provided root pane but that do not
        // exceed its horizontal borders (y and y + rows)
        let Some(root_pane_geom) = self.get_pane_geom(root_pane_id) else {
            log::error!("Could nto find root pane geom");
            return vec![];
        };
        let Some(neighbor_pane_ids) = self.neighbor_pane_ids(root_pane_id, Direction::Left).ok()
        else {
            log::error!("Could not find neighbor pane ids to the left");
            return vec![];
        };
        let neighbor_pane_ids = neighbor_pane_ids
            .iter()
            .filter(|pane_id| {
                self.pane_is_between_horizontal_borders(
                    pane_id,
                    root_pane_geom.y,
                    root_pane_geom.y + root_pane_geom.rows.as_usize(),
                )
            })
            .copied()
            .collect::<Vec<_>>();
        // we only want to return these if they cover the entire horizontal surface of the root pane id
        // (as in - one of the panes contains its y and one of the panes contains its y + rows)
        let mut boundaries_of_pane_ids = vec![];
        for p_id in &neighbor_pane_ids {
            let mut horizontal_boundaries_of_pane = self.get_horizontal_boundaries_of_pane(p_id);
            boundaries_of_pane_ids.append(&mut horizontal_boundaries_of_pane);
        }
        if boundaries_of_pane_ids.contains(&root_pane_geom.y)
            && boundaries_of_pane_ids.contains(&(root_pane_geom.y + root_pane_geom.rows.as_usize()))
        {
            neighbor_pane_ids
        } else {
            vec![]
        }
    }
    pub fn stack_pane_left(&mut self, pane_id: &PaneId) -> Option<Vec<PaneId>> {
        let mut neighboring_pane_ids_to_the_left =
            self.direct_neighboring_pane_ids_to_the_left(pane_id);
        if !self.pane_ids_are_all_selectable(&neighboring_pane_ids_to_the_left) {
            return None;
        }
        if !self.pane_ids_have_the_same_x(&neighboring_pane_ids_to_the_left) {
            let (panes_with_highest_x, leftover_panes) =
                self.group_panes_by_highest_x(&neighboring_pane_ids_to_the_left);
            if let Err(e) =
                self.fill_geom_holes(&panes_with_highest_x, &leftover_panes, Direction::Left)
            {
                log::error!("Failed to fill_geom_holes_vertically_to_the_left: {}", e);
                return None;
            }
            neighboring_pane_ids_to_the_left = panes_with_highest_x;
        }
        StackedPanes::new(self.panes.clone())
            .combine_horizontally_aligned_panes_to_stack(pane_id, neighboring_pane_ids_to_the_left)
            .non_fatal();
        StackedPanes::new(self.panes.clone())
            .expand_pane(pane_id)
            .non_fatal();
        Some(vec![*pane_id])
    }
    pub fn direct_neighboring_pane_ids_to_the_right(&self, root_pane_id: &PaneId) -> Vec<PaneId> {
        // here we look for panes that are directly to the right the provided root pane but that do not
        // exceed its horizontal borders (y and y + rows)
        let Some(root_pane_geom) = self.get_pane_geom(root_pane_id) else {
            log::error!("Could nto find root pane geom");
            return vec![];
        };
        let Some(neighbor_pane_ids) = self.neighbor_pane_ids(root_pane_id, Direction::Right).ok()
        else {
            log::error!("Could not find neighbor pane ids to the right");
            return vec![];
        };
        let neighbor_pane_ids = neighbor_pane_ids
            .iter()
            .filter(|pane_id| {
                self.pane_is_between_horizontal_borders(
                    pane_id,
                    root_pane_geom.y,
                    root_pane_geom.y + root_pane_geom.rows.as_usize(),
                )
            })
            .copied()
            .collect::<Vec<_>>();
        // we only want to return these if they cover the entire horizontal surface of the root pane id
        // (as in - one of the panes contains its y and one of the panes contains its y + rows)
        let mut boundaries_of_pane_ids = vec![];
        for p_id in &neighbor_pane_ids {
            let mut horizontal_boundaries_of_pane = self.get_horizontal_boundaries_of_pane(p_id);
            boundaries_of_pane_ids.append(&mut horizontal_boundaries_of_pane);
        }
        if boundaries_of_pane_ids.contains(&root_pane_geom.y)
            && boundaries_of_pane_ids.contains(&(root_pane_geom.y + root_pane_geom.rows.as_usize()))
        {
            neighbor_pane_ids
        } else {
            vec![]
        }
    }
    pub fn stack_pane_right(&mut self, pane_id: &PaneId) -> Option<Vec<PaneId>> {
        let mut neighboring_pane_ids_to_the_right =
            self.direct_neighboring_pane_ids_to_the_right(pane_id);
        if !self.pane_ids_are_all_selectable(&neighboring_pane_ids_to_the_right) {
            return None;
        }
        if !self.pane_ids_have_the_same_width(&neighboring_pane_ids_to_the_right) {
            let (panes_with_lowest_cols, leftover_panes) =
                self.group_panes_by_lowest_cols(&neighboring_pane_ids_to_the_right);
            if let Err(e) =
                self.fill_geom_holes(&panes_with_lowest_cols, &leftover_panes, Direction::Right)
            {
                log::error!("Failed to fill_geom_holes_vertically_to_the_right: {}", e);
                return None;
            }
            neighboring_pane_ids_to_the_right = panes_with_lowest_cols;
        }
        StackedPanes::new(self.panes.clone())
            .combine_horizontally_aligned_panes_to_stack(pane_id, neighboring_pane_ids_to_the_right)
            .non_fatal();
        StackedPanes::new(self.panes.clone())
            .expand_pane(pane_id)
            .non_fatal();
        Some(vec![*pane_id])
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

pub fn split(direction: SplitDirection, rect: &PaneGeom) -> Option<(PaneGeom, PaneGeom)> {
    let space = match direction {
        SplitDirection::Vertical => rect.cols,
        SplitDirection::Horizontal => rect.rows,
    };
    if let Some(p) = space.as_percent() {
        let mut halved = Dimension::percent(p / 2.0);
        halved.set_inner((space.as_usize() / 2).max(1));
        let first_rect = match direction {
            SplitDirection::Vertical => PaneGeom {
                cols: halved,
                ..*rect
            },
            SplitDirection::Horizontal => PaneGeom {
                rows: halved,
                ..*rect
            },
        };
        let second_rect = match direction {
            SplitDirection::Vertical => PaneGeom {
                x: first_rect.x + 1,
                cols: first_rect.cols,
                logical_position: None,
                ..*rect
            },
            SplitDirection::Horizontal => PaneGeom {
                y: first_rect.y + 1,
                rows: first_rect.rows,
                logical_position: None,
                ..*rect
            },
        };
        Some((first_rect, second_rect))
    } else {
        None
    }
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
