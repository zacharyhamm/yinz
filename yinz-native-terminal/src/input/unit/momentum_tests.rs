use super::*;

const PANE: Option<ScrollTarget> = Some(ScrollTarget::Pane(1));
const OTHER: Option<ScrollTarget> = Some(ScrollTarget::Pane(2));
const TICK: Duration = Duration::from_millis(16);

fn ms(millis: u64) -> Duration {
    Duration::from_millis(millis)
}

fn touch(phase: TouchPhase, lines: f64, at: Instant) -> Touch {
    Touch {
        phase,
        lines,
        at,
        target: PANE,
        friction: 2.0,
    }
}

/// A swipe of 50 ms that moves this many lines every 10 ms. The fingers lift 5 ms later.
fn swipe(start: Instant, lines: f64, friction: f64) -> Momentum {
    let mut momentum = Momentum::default();
    momentum.touch(touch(TouchPhase::Started, lines, start), TICK);
    for step in 1..=5 {
        let at = start + ms(10 * step);
        momentum.touch(touch(TouchPhase::Moved, lines, at), TICK);
    }
    momentum.note_frame(PANE, true);
    let end = Touch {
        friction,
        ..touch(TouchPhase::Ended, 0.0, start + ms(55))
    };
    momentum.touch(end, TICK);
    momentum
}

/// The lines of every step, with an answer to each.
fn glide(momentum: &mut Momentum, interval: Duration) -> Vec<f64> {
    let mut steps = Vec::new();
    while let Some(at) = momentum.wake() {
        steps.push(momentum.step(at, interval).unwrap());
        momentum.sent(at);
        momentum.note_frame(PANE, true);
    }
    steps
}

#[test]
fn momentum_speed_is_the_movement_over_the_time_it_took() {
    let mut speed = Speed::default();
    let start = Instant::now();
    assert_eq!(speed.at(start), 0.0);
    speed.push(start, 2.0);
    assert_eq!(speed.at(start), 0.0, "one event has no speed");
    speed.push(start + ms(10), 2.0);
    speed.push(start + ms(20), 2.0);
    assert!((speed.at(start + ms(20)) - 200.0).abs() < 1e-6);
    speed.push(start + ms(30), -1.0);
    assert!((speed.at(start + ms(30)) - 100.0).abs() < 1e-6);
    assert!((speed.at(start + ms(130)) - 100.0).abs() < 1e-6);
    assert_eq!(speed.at(start + ms(131)), 0.0, "the fingers rested");
}

#[test]
fn momentum_speed_covers_only_the_last_tenth_of_a_second() {
    let mut speed = Speed::default();
    let start = Instant::now();
    speed.push(start, 400.0);
    for step in 1..=20 {
        speed.push(start + ms(10 * step), 0.5);
    }
    assert!((speed.at(start + ms(200)) - 50.0).abs() < 1e-6);
    speed.push(start + ms(400), 2.0);
    assert_eq!(speed.at(start + ms(400)), 0.0, "what was before a rest");
}

#[test]
fn momentum_needs_a_fast_swipe_even_if_its_last_events_come_together() {
    let start = Instant::now();
    // 0.1 lines every 10 ms is half the speed that starts a glide.
    for (lines, glides) in [(0.1, false), (2.0, true)] {
        for apart in [Duration::ZERO, Duration::from_micros(20), ms(1)] {
            let mut momentum = Momentum::default();
            momentum.touch(touch(TouchPhase::Started, lines, start), TICK);
            for step in 1..30 {
                let at = start + ms(10 * step);
                momentum.touch(touch(TouchPhase::Moved, lines, at), TICK);
            }
            momentum.note_frame(PANE, true);
            // The window was busy for longer than the speed is measured over.
            let late = start + ms(290 + 150);
            momentum.touch(touch(TouchPhase::Moved, lines, late), TICK);
            momentum.touch(touch(TouchPhase::Moved, lines, late + apart), TICK);
            momentum.touch(touch(TouchPhase::Ended, 0.0, late + apart * 2), TICK);
            assert_eq!(momentum.is_gliding(), glides, "{lines} {apart:?}");
        }
    }
}

#[test]
fn momentum_goes_as_far_at_any_refresh_rate_and_slows_down() {
    let start = Instant::now();
    for (lines, friction) in [(2.0, 2.0), (-2.0, 2.0), (2.0, 0.5), (2.0, 10.0)] {
        for interval in [Duration::from_nanos(16_666_667), ms(7)] {
            let mut momentum = swipe(start, lines, friction);
            assert_eq!(momentum.wake(), Some(start + ms(55) + TICK));
            let steps = glide(&mut momentum, interval);
            let exact = (200.0 - STOP_LINES_PER_SECOND) / friction * f64::signum(lines);
            let total: f64 = steps.iter().sum();
            assert!((total - exact).abs() < 1e-6, "{total} {exact}");
            // The first step can have another length.
            let sizes: Vec<_> = steps[1..].iter().map(|step| step.abs()).collect();
            assert!(sizes.is_sorted_by(|a, b| a >= b), "{sizes:?}");
        }
    }
}

#[test]
fn momentum_takes_a_step_only_when_it_is_due() {
    let start = Instant::now();
    let mut momentum = swipe(start, 2.0, 2.0);
    let due = momentum.wake().unwrap();
    assert_eq!(momentum.step(due - ms(1), TICK), None);
    assert!(momentum.step(due, TICK).is_some());
    assert_eq!(momentum.step(due + ms(1), TICK), None);
    assert_eq!(momentum.wake(), Some(due + TICK));
}

#[test]
fn momentum_waits_for_an_answer_from_the_first_scroll_without_one() {
    let start = Instant::now();
    let mut momentum = swipe(start, 2.0, 0.5);
    let mut at = momentum.wake().unwrap();
    // A step that sends nothing waits for nothing.
    let silent = at + ANSWER_LIMIT + ms(100);
    while at < silent {
        assert!(momentum.step(at, TICK).is_some());
        momentum.note_frame(PANE, false);
        at = momentum.wake().unwrap();
    }
    for answered in [true, false] {
        let first = at;
        while at < first + ANSWER_LIMIT {
            assert!(momentum.step(at, TICK).is_some());
            momentum.sent(at);
            momentum.note_frame(PANE, false);
            at = momentum.wake().unwrap();
        }
        if answered {
            momentum.note_frame(PANE, true);
        }
    }
    assert_eq!(momentum.step(at, TICK), None);
    assert!(!momentum.is_active());
}

#[test]
fn momentum_ends_with_another_target_or_touch() {
    let start = Instant::now();
    let fresh = || swipe(start, 2.0, 2.0);
    for target in [None, OTHER] {
        let mut momentum = fresh();
        momentum.follow(PANE);
        assert!(momentum.is_gliding());
        momentum.follow(target);
        assert!(!momentum.is_gliding());
        let mut momentum = fresh();
        momentum.note_frame(target, true);
        assert!(!momentum.is_gliding());
    }
    for phase in [
        TouchPhase::Started,
        TouchPhase::Moved,
        TouchPhase::Ended,
        TouchPhase::Cancelled,
    ] {
        let mut momentum = fresh();
        momentum.touch(touch(phase, 0.0, start + ms(80)), TICK);
        assert!(!momentum.is_gliding(), "{phase:?}");
    }
}

#[test]
fn momentum_forgets_a_swipe_that_goes_to_another_pane() {
    let start = Instant::now();
    let mut momentum = Momentum::default();
    momentum.touch(touch(TouchPhase::Started, 9.0, start), TICK);
    momentum.touch(touch(TouchPhase::Moved, 9.0, start + ms(10)), TICK);
    momentum.note_frame(PANE, true);
    for (at, phase) in [(20, TouchPhase::Moved), (30, TouchPhase::Ended)] {
        let other = Touch {
            target: OTHER,
            ..touch(phase, 9.0, start + ms(at))
        };
        momentum.touch(other, TICK);
    }
    assert!(!momentum.is_active(), "no report of movement in the other");
}
