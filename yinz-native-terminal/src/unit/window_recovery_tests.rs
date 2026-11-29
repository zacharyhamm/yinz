use super::*;

#[test]
fn suspend_detection_compares_clocks_and_ignores_throttling() {
    let wall = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000);
    let now = Instant::now();
    let mut detector = SuspendDetector::default();
    assert!(!detector.sample(wall, now));
    // A throttled or occluded window wakes late, but both clocks advance alike.
    let late = Duration::from_secs(30);
    assert!(!detector.sample(wall + late, now + late));
    // Sleep advances only the wall clock.
    let slept = wall + late + Duration::from_secs(6);
    let awake = now + late + Duration::from_millis(500);
    assert!(detector.sample(slept, awake));
    assert!(!detector.sample(
        slept + Duration::from_secs(1),
        awake + Duration::from_secs(1)
    ));
    // Under the threshold is not a sleep.
    let next = slept + Duration::from_secs(5);
    assert!(!detector.sample(
        next,
        awake + Duration::from_secs(1) + Duration::from_millis(1)
    ));
}

#[test]
fn suspend_detection_restarts_after_a_backwards_wall_clock_step() {
    let wall = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000);
    let now = Instant::now();
    let mut detector = SuspendDetector::default();
    detector.sample(wall, now);
    let earlier = wall - Duration::from_secs(60);
    assert!(!detector.sample(earlier, now + Duration::from_secs(1)));
    assert!(detector.sample(
        earlier + Duration::from_secs(10),
        now + Duration::from_secs(2)
    ));
}

#[test]
fn recovery_notice_names_the_host_session_attempt_and_countdown() {
    let now = Instant::now();
    let tail = "Press Ctrl+Shift+Q or close this window to stop reconnecting. Input is \
                discarded, not sent later.";
    assert_eq!(
        recovery_notice(
            "box",
            "work",
            None,
            Some((2, now + Duration::from_millis(1500))),
            now,
            true,
        )
        .text(100, 12),
        format!("Reconnecting to box / work\nAttempt 2 \u{b7} next retry 2s\n{tail}")
    );
    assert_eq!(
        recovery_notice(
            "box",
            "work",
            Some((3, now + Duration::from_secs(30))),
            None,
            now,
            true,
        )
        .text(100, 12),
        format!("Reconnecting to box / work\nAttempt 3 \u{b7} connecting (30s left)\n{tail}")
    );
}

#[test]
fn recovery_notice_reserves_visible_rows_for_actions_and_discarded_input() {
    let now = Instant::now();
    let notice = |host, armed| recovery_notice(host, "work", None, None, now, armed);
    assert_eq!(
        notice("build", false).text(20, 3),
        "Retry build / work\nClose to stop\nInput discarded"
    );
    assert_eq!(
        notice("build", true).text(20, 3),
        "Retry build / work\nCtrl+Shift+Q / close\nInput discarded"
    );
    // Wide characters use two cells. Newlines in a label cannot displace a hint.
    assert_eq!(
        notice("長\nlong-hostname-longer-than-the-window", true).text(20, 3),
        "Retry 長 long-hostna\nCtrl+Shift+Q / close\nInput discarded"
    );
    assert_eq!(notice("build", true).text(20, 1), "Close | input lost");
    assert_eq!(
        notice("build", true).text(16, 2),
        "Ctrl+Shift+Q\nInput discarded"
    );
}

#[test]
fn only_a_bare_ctrl_shift_q_is_the_cancel_chord() {
    let press = |key: &str, modifiers| keyboard::Press::new(Key::Character(key.into()), modifiers);
    let chord = ModifiersState::CONTROL | ModifiersState::SHIFT;
    assert!(is_cancel_chord(&press("Q", chord)));
    assert!(is_cancel_chord(&press("q", chord)));
    assert!(!is_cancel_chord(&press("q", ModifiersState::CONTROL)));
    assert!(!is_cancel_chord(&press("Q", chord | ModifiersState::ALT)));
    assert!(!is_cancel_chord(&press("Q", chord | ModifiersState::SUPER)));
    assert!(!is_cancel_chord(&press("w", chord)));
}
