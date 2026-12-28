use super::stacked_panes::StackedPanes;
use crate::{pane::PaneGeometry, panes::PaneId};
use kasuari::{
    Expression, Solver, Strength, Variable,
    WeightedRelation::{EQ, GE},
};
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use yinz_runtime::errors::prelude::*;
use yinz_types::{
    geometry::SplitDirection,
    pane_size::{Constraint, Dimension, PaneGeom},
};

pub struct PaneResizer<'a, G: PaneGeometry + ?Sized> {
    panes: Rc<RefCell<HashMap<PaneId, &'a mut G>>>,
    vars: HashMap<PaneId, Variable>,
    solver: Solver,
    /// Set if the panes leave some of the space to none of them: the space they were last laid out
    /// in, along the direction to lay out.
    space_with_gaps: Option<usize>,
}

/// One pane's (or one stack's) extent along the axis given by `direction`, detached from the pane
/// itself. A stack is a single span, keyed by its main pane and measured over the whole stack. A
/// pane that crosses several `grid_boundaries` bands appears in each band's row of the `Grid`, so
/// spans carry the `PaneId` rather than a pane reference: `discretize_spans` rewrites `pos` and
/// `size` as scratch values, `tiles_every_band` checks them before any pane changes, and
/// `apply_spans` writes them back by id.
#[derive(Debug, Clone, Copy)]
pub(super) struct Span {
    /// `None` for a gap, see [`PaneResizer::keep_gaps`].
    pub pid: Option<PaneId>,
    direction: SplitDirection,
    pub pos: usize,
    pub size: Dimension,
    size_var: Variable,
    minimum: usize,
}

type Grid = Vec<Vec<Span>>;

impl<'a, G: PaneGeometry + ?Sized> PaneResizer<'a, G> {
    pub fn new(panes: Rc<RefCell<HashMap<PaneId, &'a mut G>>>) -> Self {
        let mut vars = HashMap::new();
        for &pane_id in panes.borrow().keys() {
            vars.insert(pane_id, Variable::new());
        }
        PaneResizer {
            panes,
            vars,
            solver: Solver::new(),
            space_with_gaps: None,
        }
    }

    /// Lay out the panes around the space between them, as if a flexible pane filled it. Without
    /// this, panes that leave a gap grow over it, or have no layout if all of them are fixed.
    /// `space` is what they were last laid out in, along the direction to lay out.
    pub(super) fn keep_gaps(&mut self, space: usize) {
        self.space_with_gaps = Some(space);
    }

    pub fn layout(&mut self, direction: SplitDirection, space: usize) -> Result<()> {
        let spans = self.preview(direction, space, |_, _| {})?;
        self.apply_spans(spans)
    }

    /// Lay out the panes without changing them, after `resize` changes the requested sizes of the
    /// spans it is called with. A stack is one span, with the id of its expanded pane.
    pub(super) fn preview(
        &mut self,
        direction: SplitDirection,
        space: usize,
        resize: impl Fn(PaneId, &mut Dimension),
    ) -> Result<Vec<Span>> {
        self.solver.reset();
        let grid = self
            .solve(direction, space, resize)
            .map_err(|err| anyhow!("{}", err))?;
        self.discretize_spans(grid, space)
    }

    fn solve(
        &mut self,
        direction: SplitDirection,
        space: usize,
        resize: impl Fn(PaneId, &mut Dimension),
    ) -> Result<Grid, String> {
        let mut grid: Grid = self
            .grid_boundaries(direction)
            .into_iter()
            .map(|b| self.spans_in_boundary(direction, b))
            .collect();
        if let Some(space) = self.space_with_gaps {
            for spans in &mut grid {
                add_gaps(direction, space, spans);
            }
        }

        for span in grid.iter_mut().flatten() {
            if let Some(pid) = span.pid {
                resize(pid, &mut span.size);
            }
        }

        // The solver can break ties in insertion order. Visit each band
        // in screen order, including the constraints within each one.
        let mut constraints = Vec::new();
        for spans in &grid {
            constraints.extend(constrain_spans(space, spans)?);
        }

        self.solver
            .add_constraints(constraints)
            .map_err(|e| format!("{:?}", e))?;

        Ok(grid)
    }

    fn discretize_spans(&mut self, mut grid: Grid, space: usize) -> Result<Vec<Span>> {
        let mut rounded_sizes: HashMap<_, _> = grid
            .iter()
            .flatten()
            .map(|s| {
                (
                    s.size_var,
                    stable_round(self.solver.get_value(s.size_var)) as isize,
                )
            })
            .collect();

        // Round f64 pane sizes to usize without gaps or overlap
        let mut finalised = Vec::new();
        for spans in &mut grid {
            let rounded_size: isize = spans.iter().map(|s| rounded_sizes[&s.size_var]).sum();
            let mut error = space as isize - rounded_size;
            let mut flex_spans: Vec<_> = spans
                .iter_mut()
                .filter(|s| !s.size.is_fixed() && !finalised.contains(&s.size_var))
                .collect();
            flex_spans.sort_by_key(|s| rounded_sizes[&s.size_var]);
            if error < 0 {
                flex_spans.reverse();
            }
            for span in flex_spans {
                rounded_sizes
                    .entry(span.size_var)
                    .and_modify(|s| *s += error.signum());
                error -= error.signum();
            }
            finalised.extend(spans.iter().map(|s| s.size_var));
        }

        // Rounding band by band can move an edge in one band and not in the next, or leave a band
        // short because all its panes were settled earlier.
        if !tiles_every_band(&grid, &rounded_sizes, space) {
            rounded_sizes = self.sizes_between_rounded_edges(&grid);
            if !tiles_every_band(&grid, &rounded_sizes, space) {
                // Fixed neighbors in different bands can put the same pane
                // at different offsets even before rounding.
                self.constrain_geometry(&grid)?;
                rounded_sizes = self.sizes_between_rounded_edges(&grid);
                if !tiles_every_band(&grid, &rounded_sizes, space) {
                    return Err(YinzError::PaneLayoutRejected)
                        .context("rounded spans do not fit the grid");
                }
            }
        }

        // Update span positions based on their rounded sizes
        for spans in &mut grid {
            let mut offset = 0;
            for span in spans {
                span.pos = offset;
                let sz = rounded_sizes[&span.size_var];
                span.size.set_inner(sz as usize);
                offset += span.size.as_usize();
            }
        }

        Ok(grid.into_iter().flatten().collect())
    }

    /// Fall back to the full geometric constraints. Each pane has one
    /// starting edge across all its bands, and each member needs a cell.
    /// A percentage can be worth different numbers of cells in bands with
    /// different fixed panes. When several solutions are equally close to
    /// those targets, preserve the ratios of adjacent flexible panes.
    fn constrain_geometry(&mut self, grid: &Grid) -> Result<()> {
        let mut starts: HashMap<Variable, Expression> = HashMap::new();
        let mut constraints = Vec::new();
        for band in grid {
            let mut offset = Expression::from_constant(0.0);
            for span in band {
                if let Some(start) = starts.get(&span.size_var) {
                    if *start != offset {
                        constraints.push(offset.clone() | EQ(Strength::REQUIRED) | start.clone());
                    }
                } else {
                    starts.insert(span.size_var, offset.clone());
                    constraints.push(span.size_var | GE(Strength::REQUIRED) | span.minimum as f64);
                }
                offset += span.size_var;
            }
            for pair in band.windows(2) {
                let (a, b) = (pair[0], pair[1]);
                if let (Some(x), Some(y)) = (a.size.as_percent(), b.size.as_percent())
                    && x > 0.0
                    && y > 0.0
                {
                    constraints.push((a.size_var / x) | EQ(Strength::WEAK) | (b.size_var / y));
                }
            }
        }
        self.solver
            .add_constraints(constraints)
            .map_err(|_| YinzError::PaneLayoutRejected)
            .context("cannot fit all panes at their shared edges and minimum sizes")
    }

    /// Sizes as differences of rounded edges, so that an edge several bands share lands on the same
    /// cell in each of them.
    fn sizes_between_rounded_edges(&self, grid: &Grid) -> HashMap<Variable, isize> {
        let mut sizes = HashMap::new();
        for spans in grid {
            let mut edge = 0.0;
            for span in spans {
                let next_edge = edge + self.solver.get_value(span.size_var);
                sizes.insert(
                    span.size_var,
                    stable_round(next_edge) as isize - stable_round(edge) as isize,
                );
                edge = next_edge;
            }
        }
        sizes
    }

    pub(super) fn apply_spans(&mut self, spans: Vec<Span>) -> Result<()> {
        let err_context = || "Failed to apply spans".to_string();
        let mut geoms_changed = false;
        for span in spans {
            let Some(pid) = span.pid else {
                continue;
            };
            let Some(pane_is_stacked) = self
                .panes
                .borrow()
                .get(&pid)
                .map(|p| p.current_geom().is_stacked())
            else {
                continue;
            };
            if pane_is_stacked {
                let Some(current_geom) =
                    StackedPanes::new(self.panes.clone()).position_and_size_of_stack(&pid)
                else {
                    continue;
                };
                let new_geom = match span.direction {
                    SplitDirection::Horizontal => PaneGeom {
                        x: span.pos,
                        cols: span.size,
                        ..current_geom
                    },
                    SplitDirection::Vertical => PaneGeom {
                        y: span.pos,
                        rows: span.size,
                        ..current_geom
                    },
                };
                StackedPanes::new(self.panes.clone()).resize_panes_in_stack(&pid, new_geom)?;
                if new_geom.rows.as_usize() != current_geom.rows.as_usize()
                    || new_geom.cols.as_usize() != current_geom.cols.as_usize()
                {
                    geoms_changed = true;
                }
            } else {
                let mut panes = self.panes.borrow_mut();
                let Some(pane) = panes.get_mut(&pid) else {
                    continue;
                };
                let current_geom = pane.position_and_size();
                let new_geom = match span.direction {
                    SplitDirection::Horizontal => PaneGeom {
                        x: span.pos,
                        cols: span.size,
                        ..pane.current_geom()
                    },
                    SplitDirection::Vertical => PaneGeom {
                        y: span.pos,
                        rows: span.size,
                        ..pane.current_geom()
                    },
                };
                if new_geom.rows.as_usize() != current_geom.rows.as_usize()
                    || new_geom.cols.as_usize() != current_geom.cols.as_usize()
                {
                    geoms_changed = true;
                }
                if pane.geom_override().is_some() {
                    pane.set_geom_override(new_geom);
                } else {
                    pane.set_geom(new_geom);
                }
            }
        }
        if geoms_changed {
            Ok(())
        } else {
            // probably a rounding issue - this might be considered an error depending on who
            // called us - if it's an explicit resize operation, it's clearly an error (the user
            // wanted to resize and doesn't care about percentage rounding), if it's resizing the
            // terminal window as a whole, it might not be
            Err(YinzError::PaneSizeUnchanged).with_context(err_context)
        }
    }

    fn grid_boundaries(&self, direction: SplitDirection) -> Vec<(usize, usize)> {
        // Select the spans running *perpendicular* to the direction of resize
        let spans: Vec<Span> = self
            .panes
            .borrow()
            .values()
            .filter_map(|p| self.get_span(!direction, p))
            .collect();

        let mut last_edge = 0;
        let mut bounds = Vec::new();
        let mut edges: Vec<usize> = spans.iter().map(|s| s.pos + s.size.as_usize()).collect();
        edges.sort_unstable();
        edges.dedup();
        for next in edges {
            let next_edge = next;
            bounds.push((last_edge, next_edge));
            last_edge = next_edge;
        }
        bounds
    }

    fn spans_in_boundary(&self, direction: SplitDirection, boundary: (usize, usize)) -> Vec<Span> {
        let bwn = |v, (s, e)| s <= v && v < e;
        let mut spans: Vec<_> = self
            .panes
            .borrow()
            .values()
            .filter(|p| match self.get_span(!direction, p) {
                Some(s) => {
                    let span_bounds = (s.pos, s.pos + s.size.as_usize());
                    bwn(span_bounds.0, boundary)
                        || (bwn(boundary.0, span_bounds)
                            && (bwn(boundary.1, span_bounds) || boundary.1 == span_bounds.1))
                },
                None => false,
            })
            .filter_map(|p| self.get_span(direction, p))
            .collect();
        spans.sort_unstable_by_key(|s| s.pos);
        spans
    }

    fn get_span(&self, direction: SplitDirection, pane: &G) -> Option<Span> {
        let geom = pane.current_geom();
        let (position_and_size, min_rows) = if geom.is_expanded_in_stack() {
            StackedPanes::new(self.panes.clone()).stack_geometry(&pane.pid())?
        } else if geom.is_stacked() {
            // A title is already part of the expanded pane's rectangle.
            return None;
        } else {
            (geom, 1)
        };
        let size_var = *self.vars.get(&pane.pid())?;
        match direction {
            SplitDirection::Horizontal => Some(Span {
                pid: Some(pane.pid()),
                direction,
                pos: position_and_size.x,
                size: position_and_size.cols,
                minimum: 1,
                size_var,
            }),
            SplitDirection::Vertical => Some(Span {
                pid: Some(pane.pid()),
                direction,
                pos: position_and_size.y,
                size: position_and_size.rows,
                minimum: min_rows,
                size_var,
            }),
        }
    }
}

/// Put a flexible span into each gap between `spans`, the panes of one band in order. The gaps get
/// what the percentages of the panes leave.
fn add_gaps(direction: SplitDirection, space: usize, spans: &mut Vec<Span>) {
    let mut gaps = Vec::new();
    let mut edge = 0;
    for (index, span) in spans.iter().enumerate() {
        if span.pos > edge {
            gaps.push((index, edge));
        }
        edge = span.pos + span.size.as_usize();
    }
    let percent: f64 = spans.iter().filter_map(|span| span.size.as_percent()).sum();
    let is_full = || {
        // A display too small for the panes leaves them where they were on a larger one, or as
        // large as it is. That they have no gap then does not mean that they fill the band.
        let displaced = edge > space || spans.iter().all(|span| span.size.is_fixed());
        !gaps.is_empty() || !displaced || percent >= 100.0
    };
    if edge < space || !is_full() {
        gaps.push((spans.len(), edge));
    }
    let share = (100.0 - percent).max(0.0) / gaps.len() as f64;
    for (index, pos) in gaps.into_iter().rev() {
        let gap = Span {
            pid: None,
            direction,
            pos,
            size: Dimension::percent(share),
            size_var: Variable::new(),
            minimum: 0,
        };
        spans.insert(index, gap);
    }
}

fn constrain_spans(space: usize, spans: &[Span]) -> Result<Vec<kasuari::Constraint>, String> {
    let mut constraints = Vec::new();

    // Calculating "flexible" space (space not consumed by fixed-size spans)
    let new_flex_space = spans.iter().fold(space, |a, s| {
        if let Constraint::Fixed(sz) = s.size.constraint {
            a.saturating_sub(sz)
        } else {
            a
        }
    });

    let has_flexible_spans = spans
        .iter()
        .any(|s| matches!(s.size.constraint, Constraint::Percent(_)));
    if new_flex_space == 0 && has_flexible_spans {
        return Err("Ran out of room for spans".into());
    }

    // Spans must use all of the available space
    let full_size = spans
        .iter()
        .fold(Expression::from_constant(0.0), |acc, s| acc + s.size_var);
    constraints.push(full_size | EQ(Strength::REQUIRED) | space as f64);

    // Try to maintain ratios and lock non-flexible sizes
    for span in spans {
        match span.size.constraint {
            Constraint::Fixed(s) => {
                constraints.push(span.size_var | EQ(Strength::REQUIRED) | s as f64)
            },
            Constraint::Percent(p) => constraints
                .push((span.size_var / new_flex_space as f64) | EQ(Strength::STRONG) | (p / 100.0)),
        };
    }

    Ok(constraints)
}

/// Whether every band fills `space` exactly, with each pane at one position in all its bands and
/// each fixed pane at its size.
fn tiles_every_band(grid: &Grid, sizes: &HashMap<Variable, isize>, space: usize) -> bool {
    let mut positions = HashMap::new();
    grid.iter().all(|spans| {
        let mut offset = 0;
        let aligned = spans.iter().all(|span| {
            let position = offset;
            let size = sizes[&span.size_var];
            offset += size;
            let keeps_size = match span.size.constraint {
                Constraint::Fixed(fixed) => size == fixed as isize,
                Constraint::Percent(_) => true,
            };
            size >= span.minimum as isize
                && keeps_size
                && *positions.entry(span.size_var).or_insert(position) == position
        });
        aligned && offset == space as isize
    })
}

fn stable_round(x: f64) -> f64 {
    ((x * 100.0).round() / 100.0).round()
}

/// Keep each row contiguous while retaining requested sizes for later layout changes.
pub(super) fn agent_widths(
    panes: &[(PaneId, PaneGeom, usize, usize)],
    ui: &[PaneGeom],
) -> Result<HashMap<PaneId, (usize, usize)>> {
    use kasuari::WeightedRelation::LE;

    if !panes.iter().any(|(_, _, limit, _)| *limit > 0) {
        return Ok(HashMap::new());
    }
    // UI sharing a content row prevents packing across the whole row.
    if ui.iter().any(|ui| {
        panes.iter().any(|(_, geom, _, _)| {
            ui.y < geom.y + geom.rows.as_usize() && geom.y < ui.y + ui.rows.as_usize()
        })
    }) {
        return Ok(HashMap::new());
    }
    let start = panes
        .iter()
        .map(|(_, geom, _, _)| geom.x)
        .min()
        .context("missing grid start")?;
    let end = panes
        .iter()
        .map(|(_, geom, _, _)| geom.x + geom.cols.as_usize())
        .max()
        .context("missing grid end")?;
    let available = end - start;
    if available == 0 {
        return Ok(HashMap::new());
    }
    let mut stacks = HashMap::new();
    let vars: HashMap<_, _> = panes
        .iter()
        .map(|(id, geom, _, _)| {
            let vars = geom
                .stacked
                .map(|stack| {
                    *stacks
                        .entry(stack)
                        .or_insert_with(|| (Variable::new(), Variable::new()))
                })
                .unwrap_or_else(|| (Variable::new(), Variable::new()));
            (*id, vars)
        })
        .collect();
    let total = Variable::new();
    let mut solver = Solver::new();
    let mut constraints = vec![
        total | LE(Strength::REQUIRED) | available as f64,
        total | EQ(Strength::MEDIUM) | available as f64,
    ];
    let mut edges: Vec<_> = panes
        .iter()
        .flat_map(|(_, geom, _, _)| [geom.y, geom.y + geom.rows.as_usize()])
        .collect();
    edges.sort_unstable();
    edges.dedup();
    for band in edges.windows(2) {
        let mut row: Vec<_> = panes
            .iter()
            .filter(|(_, geom, _, _)| geom.y <= band[0] && geom.y + geom.rows.as_usize() > band[0])
            .collect();
        row.sort_by_key(|(_, geom, _, _)| geom.x);
        let mut edge = Expression::from_constant(0.0);
        for (id, _, _, _) in &row {
            let (x, width) = vars[id];
            constraints.push(x | EQ(Strength::REQUIRED) | edge);
            edge = x + width;
        }
        if !row.is_empty() {
            constraints.push(edge | EQ(Strength::REQUIRED) | total);
        }
    }
    for (id, geom, limit, minimum) in panes {
        let (_, width) = vars[id];
        let minimum = geom.cols.as_usize().min(*minimum);
        let minimum = if *limit > 0 {
            minimum.min(*limit)
        } else {
            minimum
        };
        constraints.push(width | GE(Strength::REQUIRED) | minimum as f64);
        if *limit > 0 {
            // A user can request less than the cap, even when the packed grid has spare room.
            constraints
                .push(width | LE(Strength::REQUIRED) | (*limit).min(geom.cols.as_usize()) as f64);
        }
        if geom.cols.is_fixed() && *limit == 0 {
            constraints.push(width | EQ(Strength::STRONG) | geom.cols.as_usize() as f64);
        } else {
            constraints.push(
                width
                    | EQ(Strength::WEAK)
                    | (total * (geom.cols.as_usize() as f64 / available as f64)),
            );
        }
    }
    match solver.add_constraints(constraints) {
        Ok(()) => {},
        Err(kasuari::AddConstraintError::UnsatisfiableConstraint) => return Ok(HashMap::new()),
        Err(err) => return Err(anyhow!("failed to constrain agent grid: {err:?}")),
    }
    let used = stable_round(solver.get_value(total)) as usize;
    let origin = start + available.saturating_sub(used) / 2;
    Ok(panes
        .iter()
        .map(|(id, _, _, _)| {
            let (x, width) = vars[id];
            let start = stable_round(solver.get_value(x)) as usize;
            let end = stable_round(solver.get_value(x) + solver.get_value(width)) as usize;
            (*id, (origin + start, end.saturating_sub(start)))
        })
        .collect())
}

pub(super) fn agent_width_input(
    pane: &(impl PaneGeometry + ?Sized),
) -> (PaneId, PaneGeom, usize, usize) {
    let offset = pane.get_content_offset();
    let limit = pane.max_content_width();
    let outer_limit = if limit == 0 {
        0
    } else {
        limit
            .saturating_add(offset.left)
            .saturating_add(offset.right)
    };
    let minimum = pane
        .min_width()
        .max(offset.left.saturating_add(offset.right).saturating_add(1));
    (pane.pid(), pane.current_geom(), outer_limit, minimum)
}
