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
            false,
        )
        .text(100, 12),
        format!("Stale · reconnecting to box / work\nAttempt 2 \u{b7} next retry 2s\n{tail}")
    );
    assert_eq!(
        recovery_notice(
            "box",
            "work",
            Some((3, now + Duration::from_secs(30))),
            None,
            now,
            true,
            false,
        )
        .text(100, 12),
        format!(
            "Stale · reconnecting to box / work\nAttempt 3 \u{b7} connecting (30s left)\n{tail}"
        )
    );
}

#[test]
fn recovery_notice_reserves_visible_rows_for_actions_and_discarded_input() {
    let now = Instant::now();
    let notice = |host, armed| recovery_notice(host, "work", None, None, now, armed, false);
    assert_eq!(
        notice("build", false).text(20, 3),
        "Stale build / work\nClose to stop\nInput discarded"
    );
    assert_eq!(
        notice("build", true).text(20, 3),
        "Stale build / work\nCtrl+Shift+Q / close\nInput discarded"
    );
    // Wide characters use two cells. Newlines in a label cannot displace a hint.
    assert_eq!(
        notice("長\nlong-hostname-longer-than-the-window", true).text(20, 3),
        "Stale 長 long-hostna\nCtrl+Shift+Q / close\nInput discarded"
    );
    assert_eq!(notice("build", true).text(20, 1), "Close | input lost");
    assert_eq!(
        notice("build", true).text(16, 2),
        "Close to stop\nInput discarded"
    );
}

#[test]
fn recovery_notice_wraps_the_destination_and_keeps_countdown_digits_together() {
    let now = Instant::now();
    let retry = Some((6, now + Duration::from_secs(12)));
    let notice = recovery_notice(
        "build-east.example.com",
        "release",
        None,
        retry,
        now,
        true,
        false,
    );
    let hints = "Ctrl+Shift+Q / close\nInput discarded";
    assert_eq!(
        notice.text(24, 12),
        format!("Stale build-east.example\n.com / release\nAttempt 6 · next retry\n12s\n{hints}")
    );
    assert_eq!(
        notice.text(24, 5),
        format!("Stale build-east.example\n.com / release\n#6 in 12s\n{hints}")
    );
    assert_eq!(
        notice.text(24, 4),
        format!("Stale build-east.example\n#6 in 12s\n{hints}")
    );
    assert_eq!(
        notice.text(24, 3),
        format!("Stale build-east.example\n{hints}")
    );
    assert_eq!(notice.text(24, 2), hints);

    let active = recovery_notice("build", "release", retry, None, now, true, false);
    assert_eq!(
        active.text(24, 4),
        format!("Stale build / release\n#6: 12s left\n{hints}")
    );
}

#[test]
fn recovery_notice_wraps_wide_characters_and_sanitizes_label_breaks() {
    let now = Instant::now();
    let notice = recovery_notice(
        "abcde界\u{2028}z",
        "work",
        None,
        Some((6, now + Duration::from_secs(12))),
        now,
        true,
        false,
    );
    // Only one cell remains on the first row. The wide character starts on the next.
    assert_eq!(
        notice.text(12, 8),
        "Stale abcde\n界 z / work\nAttempt 6 ·\nnext retry\n12s\nCtrl+Shift+Q\nClose\nKeys lost"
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

#[test]
fn recovery_notice_keeps_retry_distinct_from_progress() {
    let now = Instant::now();
    let next = (3, now + Duration::from_secs(2));
    let host = "長-long-hostname-that-takes-many-columns";
    let backoff = recovery_notice(host, "work", None, Some(next), now, true, true);
    let text = backoff.text(22, 6);
    assert!(text.starts_with("Stale 長"));
    assert!(text.contains("#3 in 2s"));
    assert!(text.contains("Ctrl+Shift+R to retry"));
    assert!(text.contains("Ctrl+Shift+Q / close"));
    let active = recovery_notice(host, "work", Some(next), None, now, true, false);
    assert!(!active.text(22, 6).contains("Ctrl+Shift+R"));
    assert!(backoff.text(10, 1).contains("Close"));
}
