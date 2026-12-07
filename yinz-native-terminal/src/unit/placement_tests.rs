use super::*;

fn monitor(name: &str, origin: [i32; 2], size: [u32; 2]) -> Monitor {
    Monitor {
        name: Some(name.into()),
        origin,
        size,
    }
}

fn available(monitor: Monitor, scale: f64) -> Available {
    Available { monitor, scale }
}

fn bounds(
    inner: [u32; 2],
    outer: Option<[i32; 2]>,
    monitor: Option<Monitor>,
    scale: f64,
) -> Bounds {
    Bounds {
        inner,
        outer,
        monitor,
        scale,
    }
}

fn windowed(current: Bounds) -> WindowState {
    WindowState {
        current,
        normal: None,
        maximized: false,
        fullscreen: false,
    }
}

fn visible(placement: &Placement, target: &Available) -> bool {
    let Some(position) = placement.position else {
        return false;
    };
    let width = (placement.inner.width * target.scale).round() as i64;
    let height = (placement.inner.height * target.scale).round() as i64;
    let [x, y] = target.monitor.origin.map(i64::from);
    let [w, h] = target.monitor.size.map(i64::from);
    i64::from(position.x) >= x
        && i64::from(position.y) >= y
        && i64::from(position.x) + width <= x + w
        && i64::from(position.y) + height <= y + h
}

#[test]
fn placement_matched_monitor_keeps_position_and_logical_extent() {
    let left = monitor("DP-1", [0, 0], [2560, 1440]);
    let right = monitor("DP-2", [2560, 0], [3840, 2160]);
    let state = windowed(bounds(
        [1600, 1000],
        Some([2700, 200]),
        Some(right.clone()),
        2.0,
    ));
    let screens = [available(left, 1.0), available(right, 2.0)];
    let placement = plan(&state, &screens, Some(0), Backend::X11);
    assert_eq!(placement.monitor, Some(1));
    assert!(!placement.fallback);
    assert_eq!(placement.inner, LogicalSize::new(800.0, 500.0));
    assert_eq!(placement.position, Some(PhysicalPosition::new(2700, 200)));
    assert!(!placement.maximized && !placement.fullscreen);
}

#[test]
fn placement_removed_monitor_falls_back_to_the_primary_and_stays_visible() {
    let gone = monitor("HDMI-1", [1920, 0], [1920, 1080]);
    let state = windowed(bounds([1200, 800], Some([2500, 900]), Some(gone), 1.0));
    let primary = available(monitor("eDP-1", [0, 0], [1366, 768]), 1.0);
    let other = available(monitor("DP-3", [-1280, 0], [1280, 1024]), 1.0);
    for backend in [Backend::X11, Backend::MacOs] {
        let screens = [other.clone(), primary.clone()];
        let placement = plan(&state, &screens, Some(1), backend);
        assert_eq!(placement.monitor, Some(1));
        assert!(placement.fallback);
        // The offset from the old origin (580, 900) is clamped inside the new monitor.
        assert_eq!(placement.inner, LogicalSize::new(1200.0, 768.0));
        assert_eq!(placement.position, Some(PhysicalPosition::new(166, 0)));
        assert!(visible(&placement, &primary), "{placement:?}");
    }
    // Without a known primary, the first available monitor is used.
    let placement = plan(&state, std::slice::from_ref(&other), None, Backend::X11);
    assert_eq!(placement.monitor, Some(0));
    assert!(visible(&placement, &other), "{placement:?}");
}

#[test]
fn placement_shrinks_a_window_larger_than_the_target_and_aligns_it() {
    let gone = monitor("DP-9", [0, 0], [5120, 2880]);
    let state = windowed(bounds([5000, 2800], Some([40, 40]), Some(gone), 2.0));
    let small = available(monitor("eDP-1", [100, 50], [1920, 1200]), 1.5);
    let placement = plan(&state, std::slice::from_ref(&small), None, Backend::X11);
    assert_eq!(placement.position, Some(PhysicalPosition::new(100, 50)));
    assert_eq!(placement.inner, LogicalSize::new(1280.0, 800.0));
    assert!(visible(&placement, &small));
}

#[test]
fn placement_never_positions_on_wayland_but_keeps_the_fullscreen_output() {
    let output = monitor("DP-2", [0, 0], [3840, 2160]);
    let state = WindowState {
        current: bounds([3840, 2160], None, Some(output.clone()), 2.0),
        normal: Some(bounds([1400, 900], None, Some(output.clone()), 2.0)),
        maximized: false,
        fullscreen: true,
    };
    let screens = [
        available(monitor("DP-1", [0, 0], [1920, 1080]), 1.0),
        available(output, 2.0),
    ];
    let placement = plan(&state, &screens, Some(0), Backend::Wayland);
    assert_eq!(placement.position, None);
    assert_eq!(placement.monitor, Some(1));
    assert!(placement.fullscreen);
    // Created at its normal bounds so leaving fullscreen restores them.
    assert_eq!(placement.inner, LogicalSize::new(700.0, 450.0));
}

#[test]
fn placement_maximized_opens_at_normal_bounds_on_the_matched_monitor() {
    let output = monitor("DP-1", [0, 0], [1920, 1080]);
    let state = WindowState {
        current: bounds([1920, 1050], Some([0, 30]), Some(output.clone()), 1.0),
        normal: Some(bounds(
            [1024, 768],
            Some([54, 73]),
            Some(output.clone()),
            1.0,
        )),
        maximized: true,
        fullscreen: false,
    };
    let placement = plan(&state, &[available(output, 1.0)], Some(0), Backend::X11);
    assert!(placement.maximized);
    assert_eq!(placement.inner, LogicalSize::new(1024.0, 768.0));
    assert_eq!(placement.position, Some(PhysicalPosition::new(54, 73)));
}

#[test]
fn placement_matches_a_unique_name_after_rearrangement_then_origin_and_size() {
    let saved = monitor("DP-1", [0, 0], [1920, 1080]);
    let state = windowed(bounds([800, 600], Some([100, 100]), Some(saved), 1.0));
    let moved = available(monitor("DP-1", [1920, 0], [1920, 1080]), 1.0);
    let other = available(monitor("DP-2", [0, 0], [1920, 1080]), 1.0);
    let placement = plan(&state, &[other.clone(), moved], None, Backend::X11);
    assert_eq!(placement.monitor, Some(1));
    assert!(!placement.fallback);
    // A matched monitor keeps the absolute position only when it is still visible.
    assert_eq!(placement.position, Some(PhysicalPosition::new(1920, 100)));

    let renamed = available(monitor("DP-7", [0, 0], [1920, 1080]), 1.0);
    let placement = plan(&state, &[renamed], None, Backend::X11);
    assert_eq!((placement.monitor, placement.fallback), (Some(0), false));
    assert_eq!(placement.position, Some(PhysicalPosition::new(100, 100)));
}

#[test]
fn placement_without_monitors_leaves_the_window_manager_in_charge() {
    let state = windowed(bounds([800, 600], Some([100, 100]), None, 1.25));
    let placement = plan(&state, &[], None, Backend::X11);
    assert_eq!(placement.monitor, None);
    assert_eq!(placement.position, None);
    assert_eq!(placement.inner, LogicalSize::new(640.0, 480.0));
}

/// The decorated frame, not just the inner extent, lies inside `monitor`.
fn frame_visible(position: PhysicalPosition<i32>, outer: [u32; 2], monitor: &Monitor) -> bool {
    let [x, y] = monitor.origin.map(i64::from);
    let [w, h] = monitor.size.map(i64::from);
    i64::from(position.x) >= x
        && i64::from(position.y) >= y
        && i64::from(position.x) + i64::from(outer[0]) <= x + w
        && i64::from(position.y) + i64::from(outer[1]) <= y + h
}

#[test]
fn placement_refit_keeps_the_decorated_frame_inside_after_an_edge_clamp() {
    let gone = monitor("HDMI-1", [1920, 0], [1920, 1080]);
    let state = windowed(bounds([800, 600], Some([3500, 900]), Some(gone), 1.0));
    let target = available(monitor("eDP-1", [0, 0], [1366, 768]), 1.0);
    let placement = plan(&state, std::slice::from_ref(&target), None, Backend::X11);
    // The plan clamps the inner extent to the bottom-right corner.
    let position = placement.position.unwrap();
    assert_eq!(position, PhysicalPosition::new(566, 168));
    assert!(visible(&placement, &target));
    // A 4px border and a 30px title bar push the frame past both far edges.
    let inner = PhysicalSize::new(800, 600);
    let outer = PhysicalSize::new(808, 634);
    assert!(!frame_visible(position, [808, 634], &target.monitor));
    let frame = Frame {
        position,
        monitor: target.monitor.clone(),
    };
    let refit = refit(&frame, inner, outer).unwrap();
    assert_eq!(refit.position, PhysicalPosition::new(558, 134));
    assert_eq!(refit.inner, None);
    assert!(frame_visible(refit.position, [808, 634], &target.monitor));
    // Corrected, the frame fits and nothing changes again.
    let frame = Frame {
        position: refit.position,
        ..frame
    };
    assert_eq!(super::refit(&frame, inner, outer), None);
}

#[test]
fn placement_refit_shrinks_a_monitor_sized_window_by_its_decorations() {
    let gone = monitor("DP-9", [0, 0], [5120, 2880]);
    let state = windowed(bounds([5000, 2800], Some([40, 40]), Some(gone), 2.0));
    let small = available(monitor("eDP-1", [100, 50], [1920, 1200]), 1.5);
    let placement = plan(&state, std::slice::from_ref(&small), None, Backend::MacOs);
    let position = placement.position.unwrap();
    // The inner extent fills the monitor, so the title bar would hang below it.
    let inner = PhysicalSize::new(1920, 1200);
    let frame = Frame {
        position,
        monitor: small.monitor.clone(),
    };
    let refit = refit(&frame, inner, PhysicalSize::new(1920, 1256)).unwrap();
    assert_eq!(refit.position, PhysicalPosition::new(100, 50));
    assert_eq!(refit.inner, Some(PhysicalSize::new(1920, 1144)));
    assert!(frame_visible(refit.position, [1920, 1200], &small.monitor));
}

#[test]
fn placement_refit_leaves_an_undecorated_or_fitting_frame_alone() {
    let output = monitor("DP-1", [0, 0], [1920, 1080]);
    let frame = Frame {
        position: PhysicalPosition::new(100, 100),
        monitor: output,
    };
    let inner = PhysicalSize::new(800, 600);
    assert_eq!(refit(&frame, inner, inner), None);
    assert_eq!(refit(&frame, inner, PhysicalSize::new(808, 634)), None);
}
