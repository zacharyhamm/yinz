//! The arrangement that a tab would have without the panes of apps.
//!
//! No layout names such a pane, so the panes around it take its place, as they do when it closes.
use yinz_types::pane_size::{Dimension, PaneGeom, Viewport};

/// A tiled pane of the arrangement.
#[derive(Clone, Debug)]
pub(super) struct Slot {
    pub(super) geom: PaneGeom,
    /// The pane shows an app, so the layout is without it.
    pub(super) leaves: bool,
    /// A bar keeps its size.
    pub(super) is_bar: bool,
}

/// A pane, or all panes of a stack, as indices of slots from top to bottom.
type Unit = Vec<usize>;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Axis {
    Columns,
    Rows,
}

/// Give the space of the panes that leave to the ones beside them. Returns the free area if only
/// bars stay. A gap between panes that do not line up with it stays as it is.
pub(super) fn close_gaps(slots: &mut [Slot]) -> Option<Viewport> {
    let left: Vec<_> = slots
        .iter()
        .filter(|slot| slot.leaves)
        .map(|slot| slot.geom)
        .collect();
    if left.is_empty() {
        return None;
    }
    if slots.iter().all(|slot| slot.leaves || slot.is_bar) {
        return Some(bounds(&left));
    }
    let mut units = units(slots);
    for unit in &mut units {
        shrink_stack(slots, unit);
    }
    while let Some(index) = units.iter().position(|unit| slots[unit[0]].leaves) {
        let gap = units.remove(index);
        fill(slots, &units, &gap);
    }
    None
}

fn bounds(geoms: &[PaneGeom]) -> Viewport {
    let min = |of: fn(&PaneGeom) -> usize| geoms.iter().map(of).min().unwrap_or(0);
    let max = |of: fn(&PaneGeom) -> usize| geoms.iter().map(of).max().unwrap_or(0);
    let (x, y) = (min(|geom| geom.x), min(|geom| geom.y));
    Viewport {
        x,
        y,
        cols: max(|geom| geom.x + geom.cols.as_usize()) - x,
        rows: max(|geom| geom.y + geom.rows.as_usize()) - y,
    }
}

fn units(slots: &[Slot]) -> Vec<Unit> {
    let mut units: Vec<Unit> = vec![];
    for (index, slot) in slots.iter().enumerate() {
        let stack = units.iter_mut().find(|unit| {
            slot.geom.stacked.is_some() && slots[unit[0]].geom.stacked == slot.geom.stacked
        });
        match stack {
            Some(unit) => unit.push(index),
            None => units.push(vec![index]),
        }
    }
    for unit in &mut units {
        unit.sort_by_key(|index| slots[*index].geom.y);
    }
    units
}

/// The open pane of a stack, which has the constraint of the whole stack.
fn open_member(slots: &[Slot], unit: &Unit) -> usize {
    let mut open = unit[0];
    for index in unit {
        if slots[*index].geom.rows.as_usize() > slots[open].geom.rows.as_usize() {
            open = *index;
        }
    }
    open
}

/// Take the panes that leave out of a stack that keeps others. If the open pane leaves, the next
/// one opens.
fn shrink_stack(slots: &mut [Slot], unit: &mut Unit) {
    let stays = |index: &usize| !slots[*index].leaves;
    if unit.iter().all(stays) || !unit.iter().any(stays) {
        return;
    }
    let open = open_member(slots, unit);
    let position = unit.iter().position(|index| *index == open).unwrap_or(0);
    let heir = unit[position..]
        .iter()
        .chain(unit[..position].iter().rev())
        .copied()
        .find(stays)
        .unwrap_or(open);
    let top = slots[unit[0]].geom.y;
    let rows: usize = unit
        .iter()
        .map(|index| slots[*index].geom.rows.as_usize())
        .sum();
    let mut height = slots[open].geom.rows;
    unit.retain(stays);
    let others: usize = unit
        .iter()
        .filter(|index| **index != heir)
        .map(|index| slots[*index].geom.rows.as_usize())
        .sum();
    height.set_inner(rows.saturating_sub(others));
    slots[heir].geom.rows = height;
    restack(slots, unit, top);
    if let [last] = unit[..] {
        slots[last].geom.stacked = None;
    }
}

/// Put the panes of a unit one under the other, from `top` on.
fn restack(slots: &mut [Slot], unit: &Unit, top: usize) {
    let mut y = top;
    for index in unit {
        slots[*index].geom.y = y;
        y += slots[*index].geom.rows.as_usize();
    }
}

/// Where a unit starts and how long it is.
fn span(slots: &[Slot], unit: &Unit, axis: Axis) -> (usize, usize) {
    let first = &slots[unit[0]].geom;
    match axis {
        Axis::Columns => (first.x, first.cols.as_usize()),
        Axis::Rows => {
            let rows = unit
                .iter()
                .map(|index| slots[*index].geom.rows.as_usize())
                .sum();
            (first.y, rows)
        },
    }
}

/// Grow the units on one side of the gap over it, if they line up with it.
fn fill(slots: &mut [Slot], units: &[Unit], gap: &Unit) {
    for (along, across) in [(Axis::Columns, Axis::Rows), (Axis::Rows, Axis::Columns)] {
        let (start, len) = span(slots, gap, along);
        let (side, side_len) = span(slots, gap, across);
        for before in [true, false] {
            let beside: Vec<&Unit> = units
                .iter()
                .filter(|unit| {
                    let (from, size) = span(slots, unit, along);
                    let (across_from, across_size) = span(slots, unit, across);
                    let touches = if before {
                        from + size == start
                    } else {
                        from == start + len
                    };
                    touches && across_from >= side && across_from + across_size <= side + side_len
                })
                .collect();
            let covered: usize = beside.iter().map(|unit| span(slots, unit, across).1).sum();
            if covered != side_len || beside.iter().any(|unit| slots[unit[0]].is_bar) {
                continue;
            }
            let open = open_member(slots, gap);
            let freed = match along {
                Axis::Columns => slots[open].geom.cols,
                Axis::Rows => {
                    let mut rows = slots[open].geom.rows;
                    rows.set_inner(len);
                    rows
                },
            };
            for unit in beside {
                grow(slots, unit, along, freed, before, start);
            }
            return;
        }
    }
}

fn grow(
    slots: &mut [Slot],
    unit: &Unit,
    along: Axis,
    freed: Dimension,
    before: bool,
    start: usize,
) {
    match along {
        Axis::Columns => {
            for index in unit {
                let geom = &mut slots[*index].geom;
                geom.cols = joined(geom.cols, freed);
                if !before {
                    geom.x = start;
                }
            }
        },
        Axis::Rows => {
            let open = open_member(slots, unit);
            slots[open].geom.rows = joined(slots[open].geom.rows, freed);
            let top = if before { slots[unit[0]].geom.y } else { start };
            restack(slots, unit, top);
        },
    }
}

/// Flexible space stays flexible, whichever of the two it was.
fn joined(size: Dimension, freed: Dimension) -> Dimension {
    let inner = size.as_usize() + freed.as_usize();
    let mut joined = match (size.as_percent(), freed.as_percent()) {
        (Some(size), Some(freed)) => Dimension::percent(size + freed),
        (Some(percent), None) | (None, Some(percent)) => Dimension::percent(percent),
        (None, None) => Dimension::fixed(inner),
    };
    joined.set_inner(inner);
    joined
}

#[cfg(test)]
#[path = "../unit/app_pane_gaps.rs"]
mod tests;
