//! Handled input acknowledged in native frames: when a count is due, what carries it, and that a
//! client held back never sees it before the cells it covers.
use super::*;
use yinz_terminal::output::INPUT_ACK_DELAY;
use yinz_types::keys::{BareKey, KeyWithModifier};
use yinz_types::render_negotiation::INPUT_ACKS;

const MS: Duration = Duration::from_millis(1);

impl Session {
    /// One native client that asked for acknowledgements, caught up.
    fn acknowledging() -> Self {
        let mut session = Session::unattached();
        session.offers = INPUT_ACKS;
        session.negotiate(CLIENT);
        session.catch_up(CLIENT);
        session
    }

    fn acknowledging_pair() -> Self {
        let mut session = Session::acknowledging();
        session.join_other();
        session
    }

    /// The router finished with `client`'s first `count` inputs at `at`.
    fn handled(&mut self, client_id: ClientId, count: u64, at: Instant) {
        self.paced.screen.core.pinned_now = Some(at);
        self.instruct(ScreenInstruction::InputHandled { client_id, count });
    }

    /// What the screen thread does when it wakes at `at`. Returns the passes it asked for.
    fn wake(&mut self, at: Instant) -> usize {
        self.renders_requested();
        self.paced.screen.expire_input_acks(at);
        self.renders_requested()
    }

    /// `handled`, and a wake-up once the count is due, which asks for one pass.
    #[track_caller]
    fn handled_and_due(&mut self, client: ClientId, count: u64) {
        let now = Instant::now();
        self.handled(client, count, now);
        assert_eq!(self.wake(now + INPUT_ACK_DELAY), 1);
    }

    fn key(&mut self, client: ClientId, key: BareKey, raw: &[u8]) {
        self.instruct(ScreenInstruction::WriteCharacter(
            Some(KeyWithModifier::new(key)),
            raw.to_vec(),
            false,
            client,
            None,
        ));
    }

    #[track_caller]
    fn assert_quiet(&mut self) {
        assert_eq!(self.paced.screen.input_ack_deadline(), None);
        assert_eq!(self.wake(Instant::now() + INPUT_ACK_DELAY * 9), 0);
        assert_eq!(self.render(), Rendered::default());
    }
}

#[test]
fn a_pane_key_is_acknowledged_whether_or_not_it_drew() {
    let mut session = Session::acknowledging();
    let now = Instant::now();
    session.key(CLIENT, BareKey::Char('a'), b"a");
    session.catch_up(CLIENT);
    session.handled(CLIENT, 1, now);
    assert_eq!(session.wake(now + INPUT_ACK_DELAY - MS), 0);
    assert_eq!(session.render(), Rendered::default());
    assert_eq!(session.wake(now + INPUT_ACK_DELAY), 1);
    let before = session.text(CLIENT);
    let sent = session.render().only(CLIENT);
    assert_eq!((sent.input_ack, sent.cleared), (Some(1), false));
    assert_eq!(session.text(CLIENT), before);
    session.ack(CLIENT, sent.seq);
    session.assert_quiet();

    // An answer in time goes out at once, and the count follows it.
    session.key(CLIENT, BareKey::Char('b'), b"b");
    session.handled(CLIENT, 2, now);
    session.print("echoed");
    let sent = session.render().only(CLIENT);
    assert_eq!(sent.input_ack, None);
    assert!(session.text(CLIENT).contains("echoed"));
    // The count rides on a frame that is sent anyway.
    assert_eq!(session.wake(now + INPUT_ACK_DELAY), 1);
    session.print(" twice");
    let sent = session.render().only(CLIENT);
    assert_eq!(sent.input_ack, Some(2));
    assert!(session.text(CLIENT).contains("echoed twice"));
    session.assert_quiet();
}

#[test]
fn keys_in_the_palette_and_a_menu_are_acknowledged() {
    for palette in [true, false] {
        let mut session = Session::acknowledging();
        if palette {
            session.paced.screen.toggle_command_palette(CLIENT);
        } else {
            open_menu(&mut session.paced.screen, CLIENT);
        }
        let drawn = session.render().only(CLIENT);
        session.ack(CLIENT, drawn.seq);
        // Twice, as the overlay may take a key without a change.
        let keys = if palette {
            [(BareKey::Char('z'), &b"z"[..]), (BareKey::Home, b"\x1b[H")]
        } else {
            [(BareKey::Down, &b"\x1b[B"[..]); 2]
        };
        for (count, (key, raw)) in (1..).zip(keys) {
            session.key(CLIENT, key, raw);
            if let Some(last) = session.render().native(CLIENT).last() {
                assert_eq!(last.input_ack, None);
                let seq = last.seq;
                session.ack(CLIENT, seq);
            }
            let before = session.pictures[&CLIENT].clone();
            session.handled_and_due(CLIENT, count);
            let sent = session.render().only(CLIENT);
            assert_eq!(sent.input_ack, Some(count), "palette: {palette}");
            session.pictures[&CLIENT].assert_same(&before, "an acknowledgement");
            session.ack(CLIENT, sent.seq);
        }
        let text = session.text(CLIENT);
        assert_eq!(text.contains("Copy"), !palette, "{text}");
    }
}

/// Frames sent while typing with `gap` between the keys, and after the last one. Every third key
/// draws something.
fn frames_while_typing(offers: u32, gap: Duration) -> (usize, usize) {
    let mut session = Session::unattached();
    session.offers = offers;
    session.negotiate(CLIENT);
    session.catch_up(CLIENT);
    let start = Instant::now();
    let mut frames = [0, 0];
    let mut step = |session: &mut Session, typing: bool| {
        while let Some(last) = session.render().native(CLIENT).last() {
            let seq = last.seq;
            frames[usize::from(!typing)] += 1;
            session.ack(CLIENT, seq);
        }
    };
    let mut now = start;
    for count in 1..=12 {
        now = start + gap * count;
        // The thread wakes for a deadline before it receives the next key.
        session.wake(now);
        step(&mut session, true);
        session.handled(CLIENT, count.into(), now);
        if count % 3 == 0 {
            session.print("a");
        }
        step(&mut session, true);
    }
    for wait in [1, 2, 3] {
        session.wake(now + INPUT_ACK_DELAY * wait);
        step(&mut session, false);
    }
    (frames[0], frames[1])
}

#[test]
fn steady_typing_adds_no_frame_and_a_pause_adds_one() {
    let gap = INPUT_ACK_DELAY - MS;
    assert_eq!(frames_while_typing(0, gap), (4, 0));
    assert_eq!(frames_while_typing(INPUT_ACKS, gap), (4, 1));
}

#[test]
fn each_window_gets_only_its_own_counts() {
    let mut session = Session::acknowledging_pair();
    // The idle window is not sent a frame.
    session.handled_and_due(CLIENT, 3);
    assert_eq!(session.render().only(CLIENT).input_ack, Some(3));

    let now = Instant::now();
    session.handled(CLIENT, 4, now);
    session.handled(OTHER_CLIENT, 9, now + MS);
    assert_eq!(session.wake(now + INPUT_ACK_DELAY), 1);
    assert_eq!(session.render().only(CLIENT).input_ack, Some(4));
    assert_eq!(session.wake(now + INPUT_ACK_DELAY + MS), 1);
    assert_eq!(session.render().only(OTHER_CLIENT).input_ack, Some(9));

    // Both at once, with output for both.
    session.handled(CLIENT, 5, now);
    session.handled(OTHER_CLIENT, 10, now);
    session.print("shared");
    assert_eq!(session.wake(now + INPUT_ACK_DELAY), 1);
    let rendered = session.render();
    assert_eq!(rendered.native(CLIENT)[0].input_ack, Some(5));
    assert_eq!(rendered.native(OTHER_CLIENT)[0].input_ack, Some(10));
    session.assert_quiet();
}

#[test]
fn a_held_client_gets_the_newest_count_with_the_cells_it_covers() {
    for output in [true, false] {
        let mut session = Session::acknowledging_pair();
        let mut last = 0;
        for n in 0..WINDOW_FRAMES {
            session.print(&format!("\x1b[{};1Hsent-{n}", n + 1));
            last = session.render_healthy().native(CLIENT)[0].seq;
        }
        for count in [4, 6] {
            if output {
                session.print(&format!("\x1b[9;1Hcovered-{count}"));
            }
            session.handled_and_due(CLIENT, count);
            let rendered = session.render_healthy();
            assert_eq!(rendered.native(CLIENT), []);
            assert_eq!(rendered.native(OTHER_CLIENT).len(), usize::from(output));
            // It waits for the window's ACK, not for the clock.
            assert_eq!(session.paced.screen.input_ack_deadline(), None);
        }
        session.renders_requested();
        session.ack(CLIENT, last);
        assert_eq!(session.renders_requested(), 1);
        let sent = session.render().only(CLIENT);
        assert_eq!((sent.input_ack, sent.cleared), (Some(6), false));
        assert_eq!(session.text(CLIENT).contains("covered-6"), output);
        session.pictures[&CLIENT].assert_same(&session.pictures[&OTHER_CLIENT], "recovered");
        session.ack(CLIENT, sent.seq);
        session.assert_quiet();
    }
}

#[test]
fn a_sole_held_client_gets_its_count_when_the_window_reopens() {
    for output in [true, false] {
        let mut session = Session::acknowledging();
        let sent = session.fill();
        if output {
            session.print_deferred("covered");
        }
        session.handled_and_due(CLIENT, 7);
        for _ in 0..2 {
            assert_eq!(session.render(), Rendered::default());
        }
        assert_eq!(session.paced.screen.input_ack_deadline(), None);
        session.ack(CLIENT, sent[3].seq);
        assert_eq!(session.renders_requested(), 1);
        assert_eq!(session.render().only(CLIENT).input_ack, Some(7));
        assert_eq!(session.text(CLIENT).contains("covered"), output);
        session.assert_quiet();
    }
}

#[test]
fn a_count_waits_for_a_writer_that_is_behind() {
    let mut session = Session::acknowledging();
    session.set_writer(CLIENT, 1);
    session.print("covered");
    session.handled_and_due(CLIENT, 1);
    assert_eq!(session.render(), Rendered::default());
    session.writer_drained(CLIENT);
    assert_eq!(session.renders_requested(), 1);
    assert_eq!(session.render().only(CLIENT).input_ack, Some(1));
    assert!(session.text(CLIENT).contains("covered"));
    session.assert_quiet();
}

#[test]
fn a_count_from_before_the_agreement_is_dropped() {
    let mut session = Session::unattached();
    session.offers = INPUT_ACKS;
    session.handled(CLIENT, 1, Instant::now());
    session.negotiate(CLIENT);
    assert_eq!(session.wake(Instant::now() + INPUT_ACK_DELAY), 0);
    // The first repaint fills the window by itself.
    let first = session.render().only(CLIENT);
    assert_eq!(first.input_ack, None);
    session.ack(CLIENT, first.seq);
    session.handled_and_due(CLIENT, 2);
    assert_eq!(session.render().only(CLIENT).input_ack, Some(2));
}

#[test]
fn without_the_feature_input_changes_no_frame() {
    let frames = |input: bool| {
        let mut session = Session::new(true);
        let now = Instant::now();
        let mut frames = vec![];
        for count in 1..=3 {
            if input {
                session.handled(CLIENT, count, now);
                assert_eq!(session.paced.screen.input_ack_deadline(), None);
                assert_eq!(session.wake(now + INPUT_ACK_DELAY), 0);
            }
            paced_render(&mut session.paced.screen);
            session.print(&format!("line {count}\r\n"));
            paced_render(&mut session.paced.screen);
            for (instruction, _) in session.paced.to_server.try_iter() {
                if let ServerInstruction::RenderFrames(sent) = instruction {
                    frames.push(sent);
                }
            }
        }
        frames
    };
    let without = frames(false);
    assert_eq!(without.len(), 3);
    assert_eq!(frames(true), without);
}

#[test]
fn navigation_metadata_updates_without_text_and_respects_interception() {
    use yinz_types::{render_negotiation as caps, structured_render::NavigationAction};
    let mut session = Session::unattached();
    session.offers = caps::NAVIGATION | caps::PANE_GRIDS | INPUT_ACKS;
    session.negotiate(CLIENT);
    session.catch_up(CLIENT);
    session.join_other();
    let before = session.text(CLIENT);
    let keys = vec![(
        KeyWithModifier::new(BareKey::Char('n')),
        NavigationAction::NextTab,
    )];
    session.instruct(ScreenInstruction::NavigationShortcuts(
        CLIENT,
        yinz_types::structured_render::Shortcuts {
            direct: keys.clone(),
            held_prefix: true,
            redirects: vec![KeyWithModifier::new(BareKey::Char('p'))],
        },
    ));
    let sent = session.render().only(CLIENT);
    let nav = sent.navigation.unwrap();
    assert_eq!(nav.shortcuts, keys);
    assert!(nav.held_prefix);
    assert_eq!(
        nav.redirects,
        Some(vec![KeyWithModifier::new(BareKey::Char('p'))])
    );
    assert_eq!(session.text(CLIENT), before);
    session.ack(CLIENT, sent.seq);
    session.instruct(ScreenInstruction::InterceptKeyPresses(
        crate::PluginId::new(42),
        CLIENT,
    ));
    let sent = session.render().only(CLIENT);
    let intercepted = sent.navigation.unwrap();
    assert!(intercepted.shortcuts.is_empty());
    assert!(!intercepted.held_prefix);
    assert_eq!(intercepted.redirects, Some(vec![]));
    session.ack(CLIENT, sent.seq);
    session.instruct(ScreenInstruction::ClearKeyPressesIntercepts(
        crate::PluginId::new(42),
        Some(CLIENT),
    ));
    session.handled_and_due(CLIENT, 1);
    let sent = session.render().only(CLIENT);
    assert_eq!(sent.input_ack, Some(1));
    let nav = sent.navigation.unwrap();
    assert_eq!(nav.shortcuts, keys);
    assert!(nav.held_prefix);
    assert_eq!(
        nav.redirects,
        Some(vec![KeyWithModifier::new(BareKey::Char('p'))])
    );
}

#[test]
fn navigation_metadata_survives_writer_backlog_while_another_tab_repaints() {
    use yinz_types::{render_negotiation as caps, structured_render::NavigationAction};
    let mut session = Session::unattached();
    session.offers = caps::NAVIGATION | caps::PANE_GRIDS | INPUT_ACKS;
    session.negotiate(CLIENT);
    session.catch_up(CLIENT);
    session.join_other();
    new_tab(&mut session.paced.screen, 2, TabId::new(1));
    session.catch_up_all(&[CLIENT, OTHER_CLIENT]);

    let keys = vec![(
        KeyWithModifier::new(BareKey::Char('n')),
        NavigationAction::NextTab,
    )];
    session.instruct(ScreenInstruction::NavigationShortcuts(
        CLIENT,
        yinz_types::structured_render::Shortcuts {
            direct: keys.clone(),
            held_prefix: true,
            redirects: vec![KeyWithModifier::new(BareKey::Char('p'))],
        },
    ));
    let queued = session.render().only(CLIENT);
    assert_eq!(queued.navigation.unwrap().shortcuts, keys);
    let before = session.text(CLIENT);
    session.set_writer(CLIENT, 1);
    session.instruct(ScreenInstruction::InterceptKeyPresses(
        crate::PluginId::new(42),
        CLIENT,
    ));
    session.print("other tab");
    let other = session.render().only(OTHER_CLIENT);
    assert!(session.text(OTHER_CLIENT).contains("other tab"));
    session.ack(OTHER_CLIENT, other.seq);

    // The writer drains before the viewer acknowledges the queued shortcut frame.
    session.writer_drained(CLIENT);
    let correction = session.render().only(CLIENT);
    assert!(correction.navigation.unwrap().shortcuts.is_empty());
    assert_eq!(correction.input_ack, None);
    assert_eq!(session.text(CLIENT), before);
    session.ack(CLIENT, correction.seq);
    session.assert_quiet();
}
