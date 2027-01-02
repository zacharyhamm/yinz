//! Each native client's frames say whether that client is in Locked mode: from the first one, at
//! every change, and also if nothing else of the frame is new.
use super::*;
use yinz_types::data::InputMode::{self, Locked, Normal, Pane};
use yinz_types::render_negotiation::{INPUT_ACKS, LOCKED_MODE};

impl Session {
    /// One native client that asked for the reports. Its first frame came while it was in `mode`.
    fn reporting(mode: InputMode) -> Self {
        let mut session = Session::unattached();
        session.offers = LOCKED_MODE;
        session.enter(CLIENT, mode);
        session.negotiate(CLIENT);
        let first = session.render().only(CLIENT);
        assert_eq!(first.locked, Some(mode == Locked), "{mode:?}");
        session.ack(CLIENT, first.seq);
        session.catch_up(CLIENT);
        session
    }

    fn reporting_pair() -> Self {
        let mut session = Session::reporting(Normal);
        session.join_other();
        session
    }

    /// The server says that this client changed its mode.
    fn enter(&mut self, client: ClientId, mode: InputMode) {
        self.instruct(ScreenInstruction::ChangeMode(
            mode,
            Some(Normal),
            client,
            None,
        ));
    }

    /// Leave nothing to draw, so that a pass sends only what each client has to hear.
    fn assert_settled(&mut self) {
        self.renders_requested();
        assert_eq!(self.render(), Rendered::default());
    }
}

/// What the clients heard in this pass.
fn heard(rendered: &Rendered) -> [Option<bool>; 2] {
    [CLIENT, OTHER_CLIENT].map(|client| {
        let mut said = rendered
            .native(client)
            .iter()
            .filter_map(|sent| sent.locked);
        let first = said.next();
        assert_eq!(said.next(), None, "{rendered:?}");
        first
    })
}

#[test]
fn the_first_frame_and_every_change_report_the_mode() {
    for first in [Normal, Locked] {
        let mut session = Session::reporting(first);
        let mut locked = first == Locked;
        for mode in [Locked, Locked, Pane, Normal, Locked, Normal] {
            session.enter(CLIENT, mode);
            assert_eq!(session.renders_requested(), 1);
            let rendered = session.render();
            let changed = (mode == Locked) != locked;
            locked = mode == Locked;
            assert_eq!(heard(&rendered), [changed.then_some(locked), None]);
            for sent in rendered.native(CLIENT) {
                session.ack(CLIENT, sent.seq);
            }
            session.catch_up(CLIENT);
            session.assert_settled();
        }
    }
}

/// The mode is the only thing that differs from what the client has.
#[test]
fn a_mode_alone_sends_its_client_a_frame_without_cells() {
    let mut session = Session::reporting_pair();
    for (mode, locked) in [(Locked, true), (Normal, false)] {
        let modes = &mut session.paced.screen.core.mode_info;
        modes.get_mut(&CLIENT).unwrap().mode = mode;
        let before = session.pictures[&CLIENT].clone();
        let sent = session.render().only(CLIENT);
        assert_eq!((sent.locked, sent.cleared), (Some(locked), false));
        session.pictures[&CLIENT].assert_same(&before, "a report of the mode");
        session.ack(CLIENT, sent.seq);
        session.assert_settled();
    }
}

/// The clients of a mirrored session show the same tab, and each has its own mode.
#[test]
fn another_client_changes_the_report_only_with_a_mode_for_all() {
    let mut session = Session::reporting(Normal);
    session.paced.screen.core.session_is_mirrored = true;
    session.join_other();
    session.enter(OTHER_CLIENT, Locked);
    assert_eq!(heard(&session.render()), [None, Some(true)]);
    session.catch_up_all(&[CLIENT, OTHER_CLIENT]);
    for (mode, expected) in [
        (Locked, [Some(true), None]),
        (Normal, [Some(false), Some(false)]),
        (Locked, [Some(true), Some(true)]),
    ] {
        session.instruct(ScreenInstruction::ChangeModeForAllClients(mode, None));
        assert_eq!(heard(&session.render()), expected, "{mode:?}");
        session.catch_up_all(&[CLIENT, OTHER_CLIENT]);
    }
}

#[test]
fn a_held_client_hears_its_last_mode_when_its_window_reopens() {
    for (modes, said) in [
        (&[Locked][..], Some(true)),
        (&[Locked, Normal], None),
        (&[Locked, Normal, Locked], Some(true)),
    ] {
        let mut session = Session::reporting_pair();
        let mut last = 0;
        for n in 0..WINDOW_FRAMES {
            session.print(&format!("\x1b[{};1Hsent-{n}", n + 1));
            last = session.render_healthy().native(CLIENT)[0].seq;
        }
        for mode in modes {
            session.enter(CLIENT, *mode);
            let rendered = session.render_healthy();
            assert_eq!(rendered.native(CLIENT), []);
            assert_eq!(heard(&rendered), [None, None]);
        }
        session.renders_requested();
        session.ack(CLIENT, last);
        let rendered = session.render_healthy();
        assert_eq!(heard(&rendered), [said, None], "{modes:?}");
    }
}

/// The same for a change that nothing else comes with, and for a tab without another viewer.
#[test]
fn a_held_client_hears_a_mode_that_is_its_only_change() {
    for alone in [false, true] {
        let mut session = if alone {
            Session::reporting(Normal)
        } else {
            Session::reporting_pair()
        };
        let mut last = 0;
        for n in 0..WINDOW_FRAMES {
            session.print(&format!("\x1b[{};1Hsent-{n}", n + 1));
            last = session.render_healthy().native(CLIENT)[0].seq;
        }
        let modes = &mut session.paced.screen.core.mode_info;
        modes.get_mut(&CLIENT).unwrap().mode = Locked;
        for _ in 0..2 {
            assert_eq!(session.render(), Rendered::default());
        }
        session.renders_requested();
        session.ack(CLIENT, last);
        assert_eq!(session.renders_requested(), 1);
        let sent = session.render().only(CLIENT);
        assert_eq!((sent.locked, sent.cleared), (Some(true), false));
        session.ack(CLIENT, sent.seq);
        session.assert_settled();
    }
}

/// The palette's client is in Locked mode while it is open.
#[test]
fn the_palette_reports_the_mode_that_the_server_gives_its_client() {
    let mut session = Session::reporting(Normal);
    session.paced.screen.toggle_command_palette(CLIENT);
    session.enter(CLIENT, Locked);
    let opened = session.render().only(CLIENT);
    assert_eq!(opened.locked, Some(true));
    session.ack(CLIENT, opened.seq);
    session.paced.screen.toggle_command_palette(CLIENT);
    session.enter(CLIENT, Normal);
    assert_eq!(heard(&session.render()), [Some(false), None]);
}

/// An older window does not know the record. It gets the same frames in every mode.
#[test]
fn without_the_feature_no_frame_has_a_report() {
    for offers in [0, INPUT_ACKS] {
        let mut session = Session::unattached();
        session.offers = offers;
        session.negotiate(CLIENT);
        session.catch_up(CLIENT);
        session.join_other();
        let modes = &mut session.paced.screen.core.mode_info;
        modes.get_mut(&CLIENT).unwrap().mode = Locked;
        session.assert_settled();
        for mode in [Normal, Locked] {
            session.enter(CLIENT, mode);
            session.print("text");
            let rendered = session.render();
            assert_eq!(rendered.native(CLIENT).len(), 1);
            assert_eq!(heard(&rendered), [None, None]);
            session.catch_up_all(&[CLIENT, OTHER_CLIENT]);
        }
    }
}
