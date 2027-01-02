//! Swept comet trail drawn behind jumping cursors in the native terminal window.

use std::time::{Duration, Instant};

use crate::emulation::color::Srgb;
use crate::emulation::screen_buffer::{CursorShape, TermSize};
use crate::render::scene::{CellRect, HeldOut};
use crate::text::font::CellMetrics;

/// Minimum Chebyshev cell distance required to trigger a cursor trail.
pub const MIN_JUMP_CELLS: usize = 2;

/// Distinct moves closer together than this suppress the sweep.
const RAPID_MOVE_INTERVAL: Duration = Duration::from_millis(25);

/// Duration of one cursor trail sweep from old position to new position.
pub const TRAIL_DURATION: Duration = Duration::from_millis(160);

/// Grace period for brief cursor hides (such as mid-frame TUI redraws).
pub const HIDE_GRACE: Duration = Duration::from_millis(150);

/// Peak opacity at the leading edge of a newly started trail.
pub const PEAK_ALPHA: f32 = 0.55;

/// Starting scale of the trailing end relative to the cursor size, producing a tapered comet.
const TAIL_SCALE: f32 = 0.5;

const COLLINEAR_EPSILON: f32 = 1e-4;
const DUPLICATE_EPSILON: f32 = 1e-3;
const AXIS_EPSILON_SQ: f32 = 1e-4;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TrailVertex {
    pub x: f32,
    pub y: f32,
    pub color: Srgb,
    pub alpha: f32,
}

#[derive(Debug, Default, Clone, PartialEq)]
pub struct TrailMesh {
    /// Triangle list vertices in grid pixel coordinates (relative to the grid origin).
    pub vertices: Vec<TrailVertex>,
}

impl TrailMesh {
    pub fn clear(&mut self) {
        self.vertices.clear();
    }

    pub fn is_empty(&self) -> bool {
        self.vertices.is_empty()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CursorSnapshot {
    pub row: usize,
    pub col: usize,
    /// How many columns the character under the cursor has.
    pub cols: usize,
    pub visible: bool,
    pub shape: CursorShape,
    pub color: Srgb,
}

impl CursorSnapshot {
    pub(crate) fn visible_in_pane(
        self,
        grid: TrailGrid,
        pane: &HeldOut,
        normal: CellMetrics,
    ) -> bool {
        let rect = PixelBox::from_cursor(self, grid);
        pane.regions(normal).iter().any(|region| {
            rect.left < region.right as f32
                && rect.right > region.left as f32
                && rect.top < region.bottom as f32
                && rect.bottom > region.top as f32
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct PixelBox {
    left: f32,
    top: f32,
    right: f32,
    bottom: f32,
}

impl PixelBox {
    fn from_cursor(cursor: CursorSnapshot, grid: TrailGrid) -> Self {
        let CursorSnapshot {
            row,
            col,
            cols,
            shape,
            ..
        } = cursor;
        let metrics = grid.metrics;
        let x = grid.origin.0 as f32 + (col as f32) * (metrics.width as f32);
        let y = grid.origin.1 as f32 + (row as f32) * (metrics.height as f32);
        let width = (metrics.width.max(1) as f32) * (cols as f32);
        let height = metrics.height.max(1) as f32;
        let stroke = metrics
            .stroke
            .max(1)
            .min(metrics.width.max(1))
            .min(metrics.height.max(1)) as f32;
        match shape {
            CursorShape::Block | CursorShape::Default => Self {
                left: x,
                top: y,
                right: x + width,
                bottom: y + height,
            },
            CursorShape::Beam => Self {
                left: x,
                top: y,
                right: x + stroke,
                bottom: y + height,
            },
            CursorShape::Underline => Self {
                left: x,
                top: y + (height - stroke).max(0.0),
                right: x + width,
                bottom: y + height,
            },
        }
    }

    fn centered(cx: f32, cy: f32, width: f32, height: f32) -> Self {
        let half_w = width * 0.5;
        let half_h = height * 0.5;
        Self {
            left: cx - half_w,
            top: cy - half_h,
            right: cx + half_w,
            bottom: cy + half_h,
        }
    }

    fn center(self) -> [f32; 2] {
        [
            (self.left + self.right) * 0.5,
            (self.top + self.bottom) * 0.5,
        ]
    }

    fn width(self) -> f32 {
        (self.right - self.left).max(0.0)
    }

    fn height(self) -> f32 {
        (self.bottom - self.top).max(0.0)
    }

    fn corners(self) -> [[f32; 2]; 4] {
        [
            [self.left, self.top],
            [self.right, self.top],
            [self.right, self.bottom],
            [self.left, self.bottom],
        ]
    }
}

/// Normal panes share the frame grid, so a split can move or resize one without
/// changing the grid's own dimensions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TrailPane {
    pub token: u64,
    pub content: CellRect,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct TrailGrid {
    pub pane: Option<TrailPane>,
    pub surface: Option<u64>,
    pub origin: (i32, i32),
    pub size: TermSize,
    pub metrics: CellMetrics,
}

impl TrailGrid {
    fn invalidates(self, previous: Self) -> bool {
        if let (Some(before), Some(after)) = (previous.pane, self.pane) {
            // A replacement surface can still belong to the same pane.
            return before.token == after.token && previous != self;
        }
        // Without both tokens, only changes within one surface are known resizes.
        previous.surface == self.surface
            && (previous.origin != self.origin
                || previous.size != self.size
                || previous.metrics != self.metrics)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Anchor {
    row: usize,
    col: usize,
    rect: PixelBox,
    grid: TrailGrid,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct ActiveTrail {
    from: PixelBox,
    to: PixelBox,
    color: Srgb,
    started: Instant,
    duration: Duration,
}

impl ActiveTrail {
    fn progress(&self, now: Instant) -> f32 {
        if self.duration.is_zero() {
            return 1.0;
        }
        (now.saturating_duration_since(self.started).as_secs_f32() / self.duration.as_secs_f32())
            .clamp(0.0, 1.0)
    }

    fn is_settled(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.started) >= self.duration
    }

    fn interpolated_box(&self, eased: f32, taper: bool) -> PixelBox {
        let [from_cx, from_cy] = self.from.center();
        let [to_cx, to_cy] = self.to.center();
        let cx = lerp(from_cx, to_cx, eased);
        let cy = lerp(from_cy, to_cy, eased);
        let base_w = lerp(self.from.width(), self.to.width(), eased);
        let base_h = lerp(self.from.height(), self.to.height(), eased);
        if !taper {
            return PixelBox::centered(cx, cy, base_w, base_h);
        }
        let scale = lerp(TAIL_SCALE, 1.0, eased);
        let width = (base_w * scale).max(base_w.min(1.0));
        let height = (base_h * scale).max(base_h.min(1.0));
        PixelBox::centered(cx, cy, width, height)
    }
}

#[derive(Debug, Default)]
pub struct CursorTrail {
    anchor: Option<Anchor>,
    last_move: Option<Instant>,
    hidden_since: Option<Instant>,
    active: Option<ActiveTrail>,
}

impl CursorTrail {
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    pub fn is_active(&self) -> bool {
        self.active.is_some()
    }

    pub fn observe(
        &mut self,
        snapshot: CursorSnapshot,
        grid: TermSize,
        metrics: CellMetrics,
        enabled: bool,
        now: Instant,
    ) {
        self.observe_in_grid(
            snapshot,
            TrailGrid {
                pane: None,
                surface: None,
                origin: (0, 0),
                size: grid,
                metrics,
            },
            enabled,
            now,
        );
    }

    pub(crate) fn observe_in_grid(
        &mut self,
        snapshot: CursorSnapshot,
        grid: TrailGrid,
        enabled: bool,
        now: Instant,
    ) {
        if !enabled {
            self.reset();
            return;
        }

        // A resize invalidates the anchor. Switching panes keeps it in frame pixels.
        if let Some(prev) = self.anchor
            && grid.invalidates(prev.grid)
        {
            self.reset();
        }

        if !snapshot.visible || snapshot.row >= grid.size.rows || snapshot.col >= grid.size.cols {
            let since = *self.hidden_since.get_or_insert(now);
            if now.saturating_duration_since(since) >= HIDE_GRACE {
                self.reset();
            }
            return;
        }

        if let Some(since) = self.hidden_since.take()
            && now.saturating_duration_since(since) >= HIDE_GRACE
        {
            self.reset();
        }

        let rect = PixelBox::from_cursor(snapshot, grid);
        if let Some(prev) = self.anchor {
            let jump = if prev.grid.surface == grid.surface {
                prev.row
                    .abs_diff(snapshot.row)
                    .max(prev.col.abs_diff(snapshot.col))
            } else {
                let [x, y] = prev.rect.center();
                let [next_x, next_y] = rect.center();
                let width = grid.metrics.width.min(prev.grid.metrics.width).max(1);
                let height = grid.metrics.height.min(prev.grid.metrics.height).max(1);
                ((next_x - x).abs() / width as f32)
                    .max((next_y - y).abs() / height as f32)
                    .round() as usize
            };
            // A draw can reobserve the cell already recorded by a frame or input event.
            let rapid_repeat = jump != 0
                && self.last_move.replace(now).is_some_and(|previous| {
                    now.saturating_duration_since(previous) < RAPID_MOVE_INTERVAL
                });
            if rapid_repeat {
                self.active = None;
            } else if jump >= MIN_JUMP_CELLS {
                let from = self
                    .active
                    .filter(|trail| !trail.is_settled(now))
                    .map(|trail| trail.interpolated_box(ease_out(trail.progress(now)), false))
                    .unwrap_or(prev.rect);
                self.active = Some(ActiveTrail {
                    from,
                    to: rect,
                    color: snapshot.color,
                    started: now,
                    duration: TRAIL_DURATION,
                });
            } else if let Some(active) = &mut self.active {
                active.to = rect;
                active.color = snapshot.color;
            }
        }

        self.anchor = Some(Anchor {
            row: snapshot.row,
            col: snapshot.col,
            rect,
            grid,
        });
    }

    /// Sample the trail geometry at `now` into `out`.
    /// Returns `true` while the trail is visible and animating and needs another frame.
    pub fn sample(&mut self, now: Instant, out: &mut TrailMesh) -> bool {
        out.clear();
        if let Some(since) = self.hidden_since {
            if now.saturating_duration_since(since) >= HIDE_GRACE {
                self.reset();
            }
            return false;
        }
        let Some(active) = &self.active else {
            return false;
        };
        if active.is_settled(now) {
            self.active = None;
            return false;
        }
        let color = active.color;

        let t = active.progress(now);
        let eased = ease_out(t);
        let tail = active.interpolated_box(eased, true);
        let head = active.to;

        let [tail_cx, tail_cy] = tail.center();
        let [head_cx, head_cy] = head.center();
        let axis_x = head_cx - tail_cx;
        let axis_y = head_cy - tail_cy;
        let axis_len_sq = axis_x * axis_x + axis_y * axis_y;
        if axis_len_sq <= AXIS_EPSILON_SQ {
            self.active = None;
            return false;
        }

        let mut points = Vec::with_capacity(8);
        points.extend_from_slice(&tail.corners());
        points.extend_from_slice(&head.corners());
        let hull = convex_hull(points);
        if hull.len() < 3 {
            self.active = None;
            return false;
        }

        let head_alpha = PEAK_ALPHA * (1.0 - t * t);
        let vertex = |[x, y]: [f32; 2]| {
            let projection =
                (((x - tail_cx) * axis_x + (y - tail_cy) * axis_y) / axis_len_sq).clamp(0.0, 1.0);
            TrailVertex {
                x,
                y,
                color,
                alpha: head_alpha * projection,
            }
        };

        let first = vertex(hull[0]);
        for pair in hull[1..].windows(2) {
            out.vertices.push(first);
            out.vertices.push(vertex(pair[0]));
            out.vertices.push(vertex(pair[1]));
        }

        !out.is_empty()
    }
}

fn lerp(from: f32, to: f32, t: f32) -> f32 {
    from + (to - from) * t
}

fn ease_out(progress: f32) -> f32 {
    let remaining = 1.0 - progress.clamp(0.0, 1.0);
    1.0 - remaining * remaining * remaining
}

fn cross(o: [f32; 2], a: [f32; 2], b: [f32; 2]) -> f32 {
    (a[0] - o[0]) * (b[1] - o[1]) - (a[1] - o[1]) * (b[0] - o[0])
}

/// Andrew's monotone chain over up to 8 corner points, discarding collinear interior vertices.
fn convex_hull(mut points: Vec<[f32; 2]>) -> Vec<[f32; 2]> {
    points.sort_by(|a, b| a[0].total_cmp(&b[0]).then_with(|| a[1].total_cmp(&b[1])));
    let mut unique: Vec<[f32; 2]> = Vec::with_capacity(points.len());
    for point in points {
        if let Some(last) = unique.last()
            && (point[0] - last[0]).abs() <= DUPLICATE_EPSILON
            && (point[1] - last[1]).abs() <= DUPLICATE_EPSILON
        {
            continue;
        }
        unique.push(point);
    }
    if unique.len() < 3 {
        return Vec::new();
    }

    let mut lower: Vec<[f32; 2]> = Vec::with_capacity(unique.len());
    for &point in &unique {
        while lower.len() >= 2
            && cross(lower[lower.len() - 2], lower[lower.len() - 1], point) <= COLLINEAR_EPSILON
        {
            lower.pop();
        }
        lower.push(point);
    }

    let mut upper: Vec<[f32; 2]> = Vec::with_capacity(unique.len());
    for &point in unique.iter().rev() {
        while upper.len() >= 2
            && cross(upper[upper.len() - 2], upper[upper.len() - 1], point) <= COLLINEAR_EPSILON
        {
            upper.pop();
        }
        upper.push(point);
    }

    lower.pop();
    upper.pop();
    lower.extend(upper);
    lower
}

#[cfg(test)]
#[path = "unit/cursor_trail_tests.rs"]
mod tests;
