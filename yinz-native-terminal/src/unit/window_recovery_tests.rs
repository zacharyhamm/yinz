use super::*;

fn tunnel_report(status: TunnelStatus) -> TunnelReport {
    TunnelReport {
        stats: None,
        status,
        restored_at: None,
    }
}

#[test]
fn quic_keep_alive_contact_delay_counts_awake_and_asleep_time() {
    let mut silence = Silence::default();
    let start = Instant::now();
    let wall = SystemTime::UNIX_EPOCH + Duration::from_secs(1000);
    let delay = Duration::from_millis(7500);
    let ready = tunnel_report(TunnelStatus::InContact);
    let lost = tunnel_report(TunnelStatus::ContactLost);
    silence.read(ready, delay, start);
    silence.add_sleep(Duration::from_secs(60), wall, start);
    let report = start + delay;
    silence.read(ready, delay, report);
    assert_eq!(silence.duration(report), None);
    silence.read(lost, delay, report);
    assert_eq!(silence.duration(report), Some(Duration::from_millis(67500)));
    let wake = wall + delay + Duration::from_secs(10);
    silence.add_sleep(Duration::from_secs(10), wake, report);
    let later = report + Duration::from_millis(500);
    assert_eq!(silence.duration(later), Some(Duration::from_secs(78)));
    let restored = TunnelReport {
        restored_at: Some((wake + Duration::from_millis(500), later)),
        ..ready
    };
    silence.read(restored, delay, later);
    silence.read(lost, delay, later);
    assert_eq!(silence.duration(later), Some(delay));
}

#[test]
fn quic_contact_restored_before_sleep_ends_only_the_previous_outage() {
    let start = Instant::now();
    let wall = SystemTime::UNIX_EPOCH + Duration::from_secs(1000);
    let sleep = Duration::from_secs(60);
    let poll = Duration::from_millis(500);
    let restored = TunnelReport {
        stats: None,
        status: TunnelStatus::InContact,
        restored_at: Some((wall, start)),
    };
    for (ticks, seconds) in [(15, 68), (65, 93)] {
        let delay = poll * ticks;
        for previous in [TunnelStatus::ContactLost, TunnelStatus::CheckingContact] {
            let mut silence = Silence::default();
            // An earlier sleep belongs to the outage that just ended.
            silence.add_sleep(Duration::from_secs(595), wall, start);
            silence.read(tunnel_report(previous), delay, start);
            silence.add_sleep(sleep, wall + sleep, start);
            // No further transition on a healthy short wake. The stale report
            // ends the previous warning but cannot confirm post-wake contact.
            for tick in 0..ticks {
                let now = start + tick * poll;
                silence.read(restored, delay, now);
                assert_eq!(silence.duration(now), None);
                assert!(!silence.checking);
                assert_eq!(silence.slept, sleep);
            }
            let now = start + delay;
            silence.read(tunnel_report(TunnelStatus::ContactLost), delay, now);
            assert_eq!(silence.duration(now), Some(Duration::from_secs(seconds)));
        }
    }
}

#[test]
fn quic_contact_counts_sleep_after_a_backward_clock_step() {
    let start = Instant::now();
    let wall = SystemTime::UNIX_EPOCH + Duration::from_secs(1000);
    let restored = TunnelReport {
        stats: None,
        status: TunnelStatus::InContact,
        restored_at: Some((wall, start)),
    };
    let correction = Duration::from_secs(30);
    let sleep = Duration::from_secs(60);
    for (ticks, seconds) in [(15, 68), (65, 93)] {
        let delay = SUSPEND_POLL * ticks;
        let mut detector = SuspendDetector::default();
        let mut silence = Silence::default();
        // Healthy traffic leaves the same restoration in the helper snapshot.
        assert_eq!(detector.sample(wall, start), None);
        silence.read(restored, delay, start);
        let awake = Duration::from_secs(10);
        for elapsed in [Duration::from_secs(1), awake] {
            let time = wall + elapsed - correction;
            assert_eq!(detector.sample(time, start + elapsed), None);
            silence.read(restored, delay, start + elapsed);
        }

        let wake = start + awake;
        let time = wall + awake - correction + sleep;
        let slept = detector.sample(time, wake).unwrap();
        assert_eq!(slept, sleep);
        silence.add_sleep(slept, time, wake);
        for tick in 0..ticks {
            silence.read(restored, delay, wake + SUSPEND_POLL * tick);
        }
        let lost = wake + delay;
        silence.read(tunnel_report(TunnelStatus::ContactLost), delay, lost);
        assert_eq!(silence.duration(lost), Some(Duration::from_secs(seconds)));
    }
}

#[test]
fn quic_contact_restoration_after_the_clock_sample_can_confirm_the_next_wake() {
    let mut silence = Silence::default();
    let delay = Duration::from_millis(7500);
    let sample = Instant::now();
    let sleep = Duration::from_secs(605);
    let wall = SystemTime::UNIX_EPOCH + sleep;
    let reply = Duration::from_millis(750);
    let restored = TunnelReport {
        stats: None,
        status: TunnelStatus::InContact,
        restored_at: Some((wall + reply, sample + reply)),
    };
    // Suspend between sampling the clocks and reading the helper. Contact
    // returns before that read, but the next tick detects the sleep.
    silence.read(restored, delay, sample);
    let next = Duration::from_secs(1);
    silence.add_sleep(sleep, wall + next, sample + next);
    silence.read(restored, delay, sample + next);
    assert_eq!(silence.slept, Duration::ZERO);
}

#[test]
fn quic_contact_restoration_must_be_from_after_the_latest_sleep() {
    let mut silence = Silence::default();
    let delay = Duration::from_millis(32500);
    let sleep = Duration::from_secs(580);
    let start = Instant::now();
    let wall = SystemTime::UNIX_EPOCH + Duration::from_secs(1000);
    let restored = |wall, now| TunnelReport {
        stats: None,
        status: TunnelStatus::InContact,
        restored_at: Some((wall, now)),
    };
    // A restoration unseen until wake may already be stale.
    silence.add_sleep(sleep, wall + sleep, start);
    silence.read(restored(wall, start), delay, start);
    assert_eq!(silence.slept, sleep);

    // The next wake poll itself can run after both reports.
    let second = Duration::from_secs(1);
    let wake = wall + sleep + sleep;
    silence.add_sleep(sleep, wake + second, start + second);
    let reply = Duration::from_millis(750);
    let fresh = restored(wake + reply, start + reply);
    silence.read(fresh, delay, start + second);
    assert_eq!(silence.slept, Duration::ZERO);

    // Reading that same restoration after another sleep must not clear it.
    silence.add_sleep(sleep, wake + second + sleep, start + second);
    silence.read(fresh, delay, start + second);
    assert_eq!(silence.slept, sleep);
}

#[test]
fn suspend_detection_compares_clocks_and_ignores_throttling() {
    let wall = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000);
    let now = Instant::now();
    let mut detector = SuspendDetector::default();
    assert_eq!(detector.sample(wall, now), None);
    // A throttled or occluded window wakes late, but both clocks advance alike.
    let late = Duration::from_secs(30);
    assert_eq!(detector.sample(wall + late, now + late), None);
    // Sleep advances only the wall clock.
    let slept = wall + late + Duration::from_secs(6);
    let awake = now + late + Duration::from_millis(500);
    assert_eq!(
        detector.sample(slept, awake),
        Some(Duration::from_millis(5_500))
    );
    assert_eq!(
        detector.sample(
            slept + Duration::from_secs(1),
            awake + Duration::from_secs(1)
        ),
        None
    );
    // Under the threshold is not a sleep.
    let next = slept + Duration::from_secs(5);
    assert_eq!(
        detector.sample(
            next,
            awake + Duration::from_secs(1) + Duration::from_millis(1)
        ),
        None
    );
}

#[test]
fn suspend_detection_restarts_after_a_backwards_wall_clock_step() {
    let wall = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000);
    let now = Instant::now();
    let mut detector = SuspendDetector::default();
    detector.sample(wall, now);
    let earlier = wall - Duration::from_secs(60);
    assert_eq!(detector.sample(earlier, now + Duration::from_secs(1)), None);
    assert_eq!(
        detector.sample(
            earlier + Duration::from_secs(10),
            now + Duration::from_secs(2)
        ),
        Some(Duration::from_secs(9))
    );
}

fn contact_text(host: &str, seconds: u64, columns: u32, rows: u32) -> String {
    contact_notice(host, seconds, false).text(columns, rows)
}

fn contact_notice(host: &str, seconds: u64, switching: bool) -> ContactNotice {
    ContactNotice {
        host: host.to_owned(),
        seconds: Some(seconds),
        switching,
    }
}

#[test]
fn contact_notice_warns_about_typing_while_checking_in_small_windows() {
    let notice = ContactNotice {
        host: "box".into(),
        seconds: None,
        switching: false,
    };
    assert_eq!(notice.text(18, 1), "Typing may be lost");
    assert_eq!(notice.text(12, 1), "Wait to type");
    assert_eq!(notice.text(4, 1), "Wait");
    assert_eq!(notice.text(2, 1), "…");
}

#[test]
fn contact_notice_shortens_the_hint_and_the_host_before_the_time() {
    let text = |columns, rows| contact_text("box", 12, columns, rows);
    let hint = "Typing will be sent when the link returns.";
    assert_eq!(
        text(100, 12),
        format!("No contact with box for 12 s\n{hint}")
    );
    assert_eq!(
        text(28, 4),
        "No contact with box for 12 s\nTyping will be sent when the\nlink returns."
    );
    // The unit would otherwise be alone on the second row.
    assert_eq!(
        text(26, 4),
        "No contact with box for\n12 s\nTyping will be sent when\nthe link returns."
    );
    assert_eq!(
        text(28, 2),
        "No contact with box for 12 s\nTyping is sent later"
    );
    assert_eq!(
        text(20, 3),
        "No contact with box\nfor 12 s\nTyping is sent later"
    );
    assert_eq!(text(20, 2), "No contact for 12 s\nTyping is sent later");
    assert_eq!(text(28, 1), "No contact for 12 s");
    assert_eq!(text(10, 3), "No contact\nfor 12 s");
    assert_eq!(text(18, 1), "12s");
    assert_eq!(text(3, 1), "12s");
    assert_eq!(text(2, 1), "…");
    assert_eq!(contact_text("box", 3, 2, 1), "3s");
}

/// The window may adopt the switch before the silent session gets what was typed.
#[test]
fn contact_notice_promises_no_delivery_while_a_switch_opens() {
    let text = |columns, rows| contact_notice("box", 12, true).text(columns, rows);
    assert_eq!(
        text(100, 12),
        "No contact with box for 12 s\nTyping may be lost: a switch is opening."
    );
    assert_eq!(
        text(28, 4),
        "No contact with box for 12 s\nTyping may be lost: a switch\nis opening."
    );
    assert_eq!(
        text(28, 2),
        "No contact with box for 12 s\nTyping may be lost"
    );
    assert_eq!(
        text(20, 3),
        "No contact with box\nfor 12 s\nTyping may be lost"
    );
    assert_eq!(text(20, 2), "No contact for 12 s\nTyping may be lost");
    assert_eq!(text(28, 1), "No contact for 12 s");
    for (columns, rows) in (2..=60).flat_map(|columns| (1..=5).map(move |r| (columns, r))) {
        let text = text(columns, rows);
        assert!(!text.contains("sent"), "{columns}x{rows}: {text:?}");
        // The two hints differ in length, but not in where the time and the host give way.
        assert!(
            text.lines().any(|line| line.contains("12")) || columns == 2,
            "{columns}x{rows}: {text:?}"
        );
    }
}

#[test]
fn contact_notice_keeps_the_time_beside_long_wide_and_unclean_hosts() {
    let long = "build-east-1.a-long-domain.example.com";
    assert_eq!(
        contact_text(long, 7, 30, 4),
        "No contact for 7 s\nTyping is sent later"
    );
    assert_eq!(
        contact_text("長い名前", 7, 24, 3),
        "No contact with 長い名前\nfor 7 s\nTyping is sent later"
    );
    assert_eq!(
        contact_text("b\no\u{1b}x\u{2028}", 7, 100, 4),
        contact_text("box", 7, 100, 4)
    );
}

#[test]
fn contact_notice_fits_every_size_without_splitting_the_time() {
    use unicode_width::UnicodeWidthStr;
    for host in ["box", "長い名前", "build-east-1.a-long-domain.example.com"] {
        for seconds in [3, 12, 599] {
            for (columns, rows) in (2..=60).flat_map(|columns| (1..=4).map(move |r| (columns, r))) {
                let text = contact_text(host, seconds, columns, rows);
                let context = format!("{host} {seconds} at {columns}x{rows}: {text:?}");
                assert!(text.lines().count() <= rows as usize, "{context}");
                assert!(
                    text.lines().all(|line| line.width() <= columns as usize),
                    "{context}"
                );
                let digits = seconds.to_string();
                let whole = |line: &str| {
                    line.ends_with(&format!("{digits} s")) || line == format!("{digits}s")
                };
                assert!(
                    text.lines().any(whole) || columns as usize <= digits.len(),
                    "{context}"
                );
            }
        }
    }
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
fn contact_notice_loss_is_named_while_reconnecting() {
    use unicode_width::UnicodeWidthStr;
    let now = Instant::now();
    let next = Some((2, now + Duration::from_secs(2)));
    let notice = |host, armed, retry| recovery_notice(host, "work", None, next, now, armed, retry);
    let named = |notice: &RecoveryNotice, columns, rows| {
        let typing_lost = true;
        let notice = notice.clone();
        RecoveryNotice {
            typing_lost,
            ..notice
        }
        .text(columns, rows)
    };
    let context = "Stale · reconnecting to box / work\nAttempt 2 \u{b7} next retry 2s";
    let lost = "Any unsent typing was lost.";
    let discarded = "Input is discarded, not sent later.";
    assert_eq!(
        named(&notice("box", false, false), 120, 12),
        format!("{context}\n{lost} Close this window to stop reconnecting. {discarded}")
    );
    assert_eq!(
        named(&notice("box", true, true), 120, 12),
        format!(
            "{context}\nCtrl+Shift+R to retry\n{lost} Press Ctrl+Shift+Q or close this window to \
             stop reconnecting. {discarded}"
        )
    );

    // At 40 columns the longer hint takes four rows, one more than the usual one.
    let armed = notice("box", true, true);
    assert_eq!(
        armed.text(40, 7),
        named(&armed, 40, 7).replace(&format!("{lost} "), "")
    );
    assert!(named(&armed, 40, 7).contains(lost));
    assert_eq!(named(&armed, 40, 6), armed.text(40, 6));
    // A destination of two rows needs one more.
    let long = notice("build-east.example.com", true, true);
    assert_eq!(named(&long, 40, 7), long.text(40, 7));
    assert!(named(&long, 40, 8).contains(lost));

    // It appears only below the same destination, progress and retry rows.
    for notice in [armed, long, notice("長い名前", false, false)] {
        for (columns, rows) in (2..=100).flat_map(|columns| (1..=12).map(move |r| (columns, r))) {
            let usual = notice.text(columns, rows);
            let text = named(&notice, columns, rows);
            assert!(
                text == usual || text.replace(&format!("{lost} "), "") == usual,
                "{columns}x{rows}: {text:?}"
            );
            let wrapped = |line: &str| line.width().div_ceil(columns as usize);
            assert!(
                text == usual || text.lines().map(wrapped).sum::<usize>() <= rows as usize,
                "{columns}x{rows}: {text:?}"
            );
        }
    }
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
