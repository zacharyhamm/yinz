//! Where a reopened window goes. Pure, so the rules are tested without a display.
//!
//! The saved monitor is matched among those available by (name, origin, size), then a
//! unique name, then (origin, size). When it is gone the window moves to the primary
//! monitor, or else the first one, keeping its offset from the old monitor's origin and
//! staying wholly visible. The outer position is never set on Wayland, where clients
//! cannot place themselves; there the monitor only selects fullscreen output.
//!
//! The record holds no frame size, so the plan fits the inner extent. Once the window
//! exists, [`refit`] keeps its decorated frame inside the same monitor.
use crate::resume::{Bounds, Monitor, WindowState};
use winit::dpi::{LogicalSize, PhysicalPosition, PhysicalSize};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Backend {
    Wayland,
    X11,
    MacOs,
}

/// An available monitor, as winit reports it.
#[derive(Clone, PartialEq)]
pub(crate) struct Available {
    pub monitor: Monitor,
    pub scale: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Placement {
    /// Saved physical extent over saved scale, so winit converts to the target's scale.
    pub inner: LogicalSize<f64>,
    pub position: Option<PhysicalPosition<i32>>,
    /// Index into the available monitors.
    pub monitor: Option<usize>,
    /// The saved monitor was not found, so the window moved to `monitor`.
    pub fallback: bool,
    pub maximized: bool,
    pub fullscreen: bool,
}

fn matching(saved: &Monitor, available: &[Available]) -> Option<usize> {
    let exact = available.iter().position(|a| a.monitor == *saved);
    let named = || {
        let name = saved.name.as_ref()?;
        let mut named = available
            .iter()
            .enumerate()
            .filter(|(_, a)| a.monitor.name.as_ref() == Some(name));
        let (index, _) = named.next()?;
        named.next().is_none().then_some(index)
    };
    let placed = || {
        available
            .iter()
            .position(|a| a.monitor.origin == saved.origin && a.monitor.size == saved.size)
    };
    exact.or_else(named).or_else(placed)
}

/// Fit `extent` (physical) at `origin` inside `monitor`. Returns the clamped origin and the
/// extent, shrunk to the monitor when it does not fit.
fn fit(origin: [i32; 2], extent: [u32; 2], monitor: &Monitor) -> ([i32; 2], [u32; 2]) {
    let mut placed = [0; 2];
    let mut fitted = [0; 2];
    for axis in 0..2 {
        let size = monitor.size[axis].max(1);
        let length = extent[axis].clamp(1, size);
        let start = i64::from(monitor.origin[axis]);
        let end = start + i64::from(size) - i64::from(length);
        placed[axis] = i64::from(origin[axis])
            .clamp(start, end)
            .clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32;
        fitted[axis] = length;
    }
    (placed, fitted)
}

pub(crate) fn plan(
    state: &WindowState,
    available: &[Available],
    primary: Option<usize>,
    backend: Backend,
) -> Placement {
    // A maximized or fullscreen window opens at its normal bounds, then changes state,
    // so un-maximizing returns to them.
    let base: &Bounds = if state.maximized || state.fullscreen {
        state.normal.as_ref().unwrap_or(&state.current)
    } else {
        &state.current
    };
    let saved = base.monitor.as_ref().or(state.current.monitor.as_ref());
    let matched = saved.and_then(|saved| matching(saved, available));
    let monitor = matched.or_else(|| {
        (!available.is_empty()).then(|| primary.filter(|&p| p < available.len()).unwrap_or(0))
    });
    let fallback = matched.is_none() && monitor.is_some();
    let mut inner = LogicalSize::new(
        f64::from(base.inner[0]) / base.scale,
        f64::from(base.inner[1]) / base.scale,
    );
    let mut position = None;
    if let Some(target) = monitor.map(|index| &available[index]) {
        let scale = if target.scale.is_finite() && target.scale > 0.0 {
            target.scale
        } else {
            1.0
        };
        let extent = [
            (inner.width * scale).round().max(1.0) as u32,
            (inner.height * scale).round().max(1.0) as u32,
        ];
        let saved_origin = base.outer.map(|outer| match (fallback, saved) {
            (true, Some(old)) => [
                target.monitor.origin[0].saturating_add(outer[0].saturating_sub(old.origin[0])),
                target.monitor.origin[1].saturating_add(outer[1].saturating_sub(old.origin[1])),
            ],
            (true, None) => target.monitor.origin,
            (false, _) => outer,
        });
        let (placed, fitted) = fit(
            saved_origin.unwrap_or(target.monitor.origin),
            extent,
            &target.monitor,
        );
        if fitted != extent {
            inner = LogicalSize::new(f64::from(fitted[0]) / scale, f64::from(fitted[1]) / scale);
        }
        if backend != Backend::Wayland && (saved_origin.is_some() || fallback) {
            position = Some(PhysicalPosition::new(placed[0], placed[1]));
        }
    }
    Placement {
        inner,
        position,
        monitor,
        fallback,
        maximized: state.maximized,
        fullscreen: state.fullscreen,
    }
}

/// Where a planned window was placed, so its decorated frame can be fitted later.
#[derive(Clone, PartialEq)]
pub(crate) struct Frame {
    /// The outer position the window was given or last corrected to.
    pub position: PhysicalPosition<i32>,
    pub monitor: Monitor,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Refit {
    pub position: PhysicalPosition<i32>,
    /// A smaller inner size when the decorated frame is larger than the monitor.
    pub inner: Option<PhysicalSize<u32>>,
}

/// Fit the decorated frame of a window at `frame.position` inside `frame.monitor`, given
/// its actual inner and outer sizes. `None` when the frame already fits.
pub(crate) fn refit(
    frame: &Frame,
    inner: PhysicalSize<u32>,
    outer: PhysicalSize<u32>,
) -> Option<Refit> {
    let decoration = [
        outer.width.saturating_sub(inner.width),
        outer.height.saturating_sub(inner.height),
    ];
    let extent = [
        inner.width.saturating_add(decoration[0]),
        inner.height.saturating_add(decoration[1]),
    ];
    let (placed, fitted) = fit([frame.position.x, frame.position.y], extent, &frame.monitor);
    let position = PhysicalPosition::new(placed[0], placed[1]);
    let inner = (fitted != extent).then(|| {
        PhysicalSize::new(
            fitted[0].saturating_sub(decoration[0]).max(1),
            fitted[1].saturating_sub(decoration[1]).max(1),
        )
    });
    (position != frame.position || inner.is_some()).then_some(Refit { position, inner })
}

#[cfg(test)]
#[path = "../unit/placement_tests.rs"]
mod tests;
