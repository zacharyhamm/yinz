use super::*;

#[test]
fn a_session_that_missed_its_probe_is_active_only_when_none_answered() {
    use SessionProbe::{Absent, Alive, Denied, Unresponsive};
    let select = |sessions: &[(&str, SessionProbe)]| {
        let sessions = sessions
            .iter()
            .map(|(name, status)| ((*name).into(), Duration::ZERO, *status))
            .collect();
        match select_active_session(sessions) {
            ActiveSession::None => "none".to_owned(),
            ActiveSession::One(name) => format!("one {name}"),
            ActiveSession::Busy(name) => format!("busy {name}"),
            ActiveSession::Many => "many".to_owned(),
        }
    };
    assert_eq!(select(&[]), "none");
    assert_eq!(select(&[("stale", Absent), ("denied", Denied)]), "none");
    assert_eq!(
        select(&[("stale", Absent), ("work", Unresponsive)]),
        "busy work"
    );
    assert_eq!(select(&[("a", Unresponsive), ("b", Unresponsive)]), "many");
    assert_eq!(
        select(&[("wedged", Unresponsive), ("work", Alive)]),
        "one work"
    );
    assert_eq!(select(&[("a", Alive), ("b", Alive)]), "many");
}

#[test]
fn local_list_index_order_survives_merge_rendering_and_reverse() {
    use SessionProbe::{Absent, Alive, Denied, Unresponsive};
    let candidates = [
        ("wedged", 60, Unresponsive),
        ("beta", 5, Alive),
        ("denied", 45, Denied),
        ("alpha\ntools", 15, Alive),
        ("stale", 15, Absent),
    ]
    .map(|(name, age, status)| (name.into(), Duration::from_secs(age), status));
    let checkpoints =
        ["beta", "exited", "stale", "wedged"].map(|name| (name.into(), Duration::from_secs(45)));
    let rows = order_listings_by_index(candidates.to_vec(), checkpoints.to_vec(), false);
    assert_eq!(
        rows.iter()
            .map(|(name, age, status)| (name.as_str(), age.as_secs(), *status))
            .collect::<Vec<_>>(),
        [
            ("beta", 5, SessionListing::Running),
            ("alpha\ntools", 15, SessionListing::Running),
            ("wedged", 60, SessionListing::Unresponsive),
            ("denied", 45, SessionListing::Denied),
            ("exited", 45, SessionListing::Exited),
            ("stale", 45, SessionListing::Exited),
        ]
    );
    let reversed = order_listings_by_index(candidates.to_vec(), checkpoints.to_vec(), true);
    assert!(reversed.iter().eq(rows.iter().rev()));
    let current = SessionName::new("wedged");
    for (no_formatting, short) in [(false, false), (true, false), (false, true)] {
        let lines: Vec<_> = listing_lines(&rows, no_formatting, short, Some(&current)).collect();
        assert!(lines[0].contains("beta"));
        assert!(lines[1].contains("alpha\ntools"));
        if short {
            assert_eq!(
                lines,
                [
                    "beta",
                    "alpha\ntools",
                    "wedged",
                    "denied",
                    "exited",
                    "stale"
                ]
            );
        } else {
            assert!(lines[2].contains("UNRESPONSIVE") && lines[2].ends_with("(current)"));
            assert!(lines[3].contains("UNREACHABLE"));
            assert!(lines[4].contains("EXITED"));
            assert_eq!(lines[0].contains('\x1b'), !no_formatting);
        }
    }
}

#[test]
fn local_list_index_order_gives_a_targetless_hint_for_an_unresponsive_current_session() {
    let current = SessionName::new("wedged ");
    let rows = [
        ("wedged".into(), Duration::ZERO, SessionListing::Running),
        (
            current.clone(),
            Duration::ZERO,
            SessionListing::Unresponsive,
        ),
    ];
    for no_formatting in [false, true] {
        let mut lines = listing_lines(&rows, no_formatting, false, Some(&current));
        let other = lines.next().unwrap();
        assert!(!other.contains("kill-session") && !other.contains("(current)"));

        let line = lines.next().unwrap();
        let status = if no_formatting {
            "UNRESPONSIVE"
        } else {
            "\x1b[31;1mUNRESPONSIVE\x1b[m"
        };
        assert!(
            line.ends_with(&format!(
                "({status} - see `yinz kill-session --help`) (current)"
            )),
            "{line}"
        );
    }
}

#[test]
fn ansi_index_diagnostic_escapes_control_characters_and_literal_escape_syntax() {
    for (name, expected) in [
        ("ordinary-name", "0: ordinary-name (current)"),
        ("dev\n1: tools", r#"0: "dev\n1: tools" (current)"#),
        (r"dev\n1: tools", r#"0: "dev\\n1: tools" (current)"#),
        ("\x1b\r\t", r#"0: "\u{1b}\r\t" (current)"#),
        (r#""dev""#, r#"0: "\"dev\"" (current)"#),
    ] {
        assert_eq!(indexed_session_line(0, name, true), expected);
    }
}

#[test]
fn ansi_index_diagnostic_distinguishes_literal_current_suffix() {
    assert_eq!(indexed_session_line(0, "dev", true), "0: dev (current)");
    assert_eq!(
        indexed_session_line(1, "dev (current)", false),
        r#"1: "dev (current)""#
    );
    assert_eq!(
        indexed_session_line(1, "dev (current)", true),
        r#"1: "dev (current)" (current)"#
    );
}

#[test]
fn ansi_index_diagnostic_distinguishes_edge_whitespace() {
    assert_eq!(indexed_session_line(0, "dev", false), "0: dev");
    assert_eq!(indexed_session_line(1, "dev ", false), r#"1: "dev ""#);
    assert_eq!(
        indexed_session_line(2, " dev", true),
        r#"2: " dev" (current)"#
    );
}

#[test]
fn session_recovery_commands_keep_the_exact_target_and_do_not_guess_a_pid() {
    for (name, argument) in [
        ("dev", "dev"),
        ("dev tools", "'dev tools'"),
        ("-work", "-- -work"),
        ("owner's.test", r#"'owner'\''s.test'"#),
        ("build\npreview", r#"$'build\npreview'"#),
    ] {
        let unresponsive = unresponsive_session_message(name);
        assert!(
            unresponsive.contains(&format!("yinz kill-session {argument}`")),
            "{unresponsive}"
        );
        let failed = undeliverable_kill_message(name);
        assert!(failed.contains("pgrep -af 'yinz --server '`"), "{failed}");
        for message in [&failed, &unresponsive] {
            assert!(
                message.contains(&format!("yinz delete-session --force {argument}`")),
                "{message}"
            );
        }
    }
}
