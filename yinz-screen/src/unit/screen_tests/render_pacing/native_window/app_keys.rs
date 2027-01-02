//! Each native client's frames say which keys Yinz takes from it, and which of its requests are
//! done.
use super::*;
use yinz_bus::screen::AppKeysStep;
use yinz_types::{
    app_pane::{AppPane, AppPaneId, AppPaneRequest},
    data::InputMode,
    keys::{BareKey, KeyWithModifier},
    render_negotiation::{APP_KEYS, APP_PANES},
    structured_render::{AppKeys, AppKeysRequest, KeySet, MenuKeys, OtherKeys},
};

const APP: AppPaneId = AppPaneId::new(7);
const TERMINAL: TerminalId = TerminalId::new(50);
const PLUGIN: crate::PluginId = crate::PluginId::new(9);

fn keys(taken: char) -> KeySet {
    KeySet {
        moving: [KeyWithModifier::new(BareKey::Char(taken)).with_ctrl_modifier()].into(),
        ..KeySet::default()
    }
}

impl Session {
    /// One native client that knows the keys that Yinz takes, and has no app yet.
    fn with_keys() -> Self {
        let mut session = Session::unattached();
        session.offers = APP_PANES | APP_KEYS;
        session.taken(CLIENT, Some(keys('g')));
        session.negotiate(CLIENT);
        session.catch_up(CLIENT);
        session
    }

    /// The same with an app that has the focus.
    fn with_app() -> Self {
        let mut session = Session::with_keys();
        session.open_app();
        session.catch_up(CLIENT);
        session
    }

    fn open_app(&mut self) {
        let app = AppPaneRequest::Open(AppPane::new(APP, "editor"));
        self.instruct(ScreenInstruction::AppPane(CLIENT, app));
        self.instruct(ScreenInstruction::AppPaneReserved(APP, Some(TERMINAL)));
    }

    fn step(&mut self, client: ClientId, step: AppKeysStep) {
        self.instruct(ScreenInstruction::AppKeys(client, step));
    }

    /// The server takes these keys from now on.
    fn taken(&mut self, client: ClientId, keys: Option<KeySet>) {
        self.step(client, AppKeysStep::Keys(keys));
    }

    fn ask(&mut self, client: ClientId, number: u64, request: AppKeysRequest, quoted: bool) {
        self.step(
            client,
            AppKeysStep::Asked {
                number,
                request,
                quoted,
            },
        );
    }

    /// What the screen passed on to the server. The server answers in the same order.
    fn serve(&mut self) -> Vec<u64> {
        let asked: Vec<_> = self.paced.to_server.try_iter().collect();
        let mut passed = vec![];
        for (instruction, _) in asked {
            if let ServerInstruction::AppKeysHandled(client, number) = instruction {
                passed.push(number);
                self.step(client, AppKeysStep::Handled(number));
            }
        }
        passed
    }

    /// The report of the only frame that this pass sends, which has nothing else.
    #[track_caller]
    fn report(&mut self, client: ClientId) -> AppKeys {
        assert!(self.renders_requested() > 0);
        let sent = self.render().only(client);
        assert!(!sent.cleared);
        self.ack(client, sent.seq);
        sent.app_keys.expect("a report")
    }
}

#[test]
fn the_first_frame_with_the_focus_in_an_app_has_the_keys() {
    let mut session = Session::with_keys();
    session.open_app();
    let rendered = session.render();
    let frames = rendered.native(CLIENT);
    let report = frames[0].app_keys.clone().unwrap();
    session.ack(CLIENT, frames[0].seq);
    session.catch_up(CLIENT);
    assert_eq!(report.keys, Some(keys('g')));
    assert_eq!((report.focus, report.unsettled), (Some(APP), false));

    // So has the first frame of another attachment of the same window. It learns which app that
    // is when it asks about the app, and has to wait for that.
    session.paced.screen.add_client(OTHER_CLIENT).unwrap();
    session
        .paced
        .screen
        .set_client_size(OTHER_CLIENT, SIZE)
        .unwrap();
    session.taken(OTHER_CLIENT, Some(keys('p')));
    session.negotiate(OTHER_CLIENT);
    let rendered = session.render();
    let first = rendered.native(OTHER_CLIENT)[0].app_keys.clone().unwrap();
    for client in [CLIENT, OTHER_CLIENT] {
        for sent in rendered.native(client) {
            session.ack(client, sent.seq);
        }
    }
    assert_eq!(first.keys, Some(keys('p')));
    assert_eq!((first.focus, first.unsettled), (None, true));
    let find = AppPaneRequest::Find {
        question: 1,
        apps: vec![APP],
    };
    session.instruct(ScreenInstruction::AppPane(OTHER_CLIENT, find));
    let found = session.render().native(OTHER_CLIENT)[0].app_keys.clone();
    let found = found.unwrap();
    assert!(found.same_keys);
    assert_eq!((found.focus, found.unsettled), (Some(APP), false));
}

#[test]
fn only_a_window_with_an_app_hears_of_the_keys() {
    let mut session = Session::with_keys();
    session.taken(CLIENT, Some(keys('p')));
    assert_eq!(session.renders_requested(), 0);
    assert_eq!(session.render(), Rendered::default());

    let mut session = Session::with_app();
    session.taken(CLIENT, Some(keys('p')));
    assert_eq!(session.report(CLIENT).keys, Some(keys('p')));
    // The same keys again are nothing new.
    session.taken(CLIENT, Some(keys('p')));
    assert_eq!(session.renders_requested(), 0);

    // A window without the feature gets the frames that it always got.
    let mut session = Session::unattached();
    session.offers = APP_PANES;
    session.taken(CLIENT, Some(keys('g')));
    session.negotiate(CLIENT);
    session.open_app();
    session.ask(CLIENT, 1, AppKeysRequest::Settle, false);
    session.serve();
    let rendered = session.render();
    assert!(!rendered.native(CLIENT).is_empty());
    assert!(rendered
        .native(CLIENT)
        .iter()
        .all(|sent| sent.app_keys.is_none()));
}

#[test]
fn every_request_is_answered_after_the_server_even_if_nothing_else_is_new() {
    for app in [false, true] {
        let mut session = if app {
            Session::with_app()
        } else {
            Session::with_keys()
        };
        session.join_other();
        for number in 1..=3 {
            session.ask(CLIENT, number, AppKeysRequest::Settle, false);
            // Not before the server did what the screen asked it for.
            assert_eq!(session.renders_requested(), 0);
            assert_eq!(session.serve(), [number]);
            let report = session.report(CLIENT);
            assert_eq!((report.handled, report.quoted), (number, 0), "{app}");
            assert_eq!(report.same_keys, app);
        }
        // The answer says which request was the `g` in time.
        session.ask(CLIENT, 4, AppKeysRequest::Quote, true);
        session.ask(CLIENT, 5, AppKeysRequest::Quote, false);
        session.serve();
        let report = session.report(CLIENT);
        assert_eq!((report.handled, report.quoted), (5, 4));
    }
}

#[test]
fn an_answer_waits_for_the_plugins_that_got_the_input() {
    use crate::plugins::PluginInstruction;
    let mut session = Session::with_app();
    let (to_plugin, plugins) = channels::unbounded();
    session.paced.screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(to_plugin));
    session.instruct(ScreenInstruction::InterceptKeyPresses(PLUGIN, CLIENT));
    let intercepted = session.report(CLIENT).keys.unwrap();
    assert_eq!(intercepted.others, OtherKeys::Yinz);
    assert_eq!(intercepted.moving, keys('g').moving);
    assert!(!intercepted.text);

    session.ask(CLIENT, 1, AppKeysRequest::Settle, false);
    let barrier = plugins
        .try_iter()
        .find_map(|(instruction, _)| match instruction {
            PluginInstruction::InputBarrier(PLUGIN, done) => Some(done),
            _ => None,
        });
    session.instruct(ScreenInstruction::ClearKeyPressesIntercepts(
        PLUGIN,
        Some(CLIENT),
    ));
    assert_eq!(session.report(CLIENT).keys, Some(keys('g')));
    // A later request without a plugin may not overtake the first one.
    session.ask(CLIENT, 2, AppKeysRequest::Settle, false);
    assert!(session.serve().is_empty());
    drop(barrier.expect("a barrier"));
    let settled = session
        .paced
        .to_screen
        .recv_timeout(yinz_test_support::default_timeout())
        .unwrap()
        .0;
    session.instruct(settled);
    assert_eq!(session.serve(), [2]);
    assert_eq!(session.report(CLIENT).handled, 2);
}

#[test]
fn a_report_says_what_has_the_focus_and_what_is_open() {
    let mut session = Session::with_app();
    let other = PaneId::Terminal(TerminalId::new(1));
    let focus = |session: &mut Session, pane| {
        let screen = &mut session.paced.screen;
        let tab = screen.get_active_tab_mut(CLIENT).unwrap();
        tab.focus_pane_with_id(pane, false, false, CLIENT).unwrap();
        session.instruct(ScreenInstruction::Render);
        let sent = session.render().only(CLIENT);
        session.ack(CLIENT, sent.seq);
        session.catch_up(CLIENT);
        sent.app_keys.unwrap()
    };
    let left = focus(&mut session, other);
    assert_eq!((left.focus, left.same_keys), (None, true));
    let back = focus(&mut session, PaneId::Terminal(TERMINAL));
    assert_eq!((back.focus, back.same_keys), (Some(APP), true));

    open_menu(&mut session.paced.screen, CLIENT);
    let opened = session.render().only(CLIENT);
    session.ack(CLIENT, opened.seq);
    assert_eq!(opened.app_keys.unwrap().menu, Some(MenuKeys::Ready));
    // A key that only the window knows closes it.
    session.ask(CLIENT, 1, AppKeysRequest::Interrupt, false);
    session.serve();
    let closed = session.render().only(CLIENT);
    session.ack(CLIENT, closed.seq);
    let closed = closed.app_keys.unwrap();
    assert_eq!((closed.handled, closed.menu), (1, None));
    assert!(!session.text(CLIENT).contains("Copy"));

    session.paced.screen.toggle_command_palette(CLIENT);
    let palette = session.render().only(CLIENT);
    session.ack(CLIENT, palette.seq);
    let palette = palette.app_keys.unwrap().keys.unwrap();
    assert!(palette.text);
    assert_ne!(palette.others, OtherKeys::Pane);
    session.paced.screen.toggle_command_palette(CLIENT);
    let closed = session.render().only(CLIENT).app_keys.unwrap();
    assert_eq!(closed.keys, Some(keys('g')));
}

/// The server has yet to hear of a mode that changes with the focus, or that another session no
/// longer gets the keys.
#[test]
fn keys_that_are_about_to_change_are_not_settled() {
    let mut session = Session::with_app();
    let pending = &mut session.paced.screen.core.pending_scroll_modes;
    pending.insert(CLIENT, [InputMode::Normal].into());
    let waiting = session.render().only(CLIENT);
    session.ack(CLIENT, waiting.seq);
    assert!(waiting.app_keys.unwrap().unsettled);
    session.instruct(ScreenInstruction::ChangeMode(
        InputMode::Normal,
        Some(InputMode::Normal),
        CLIENT,
        None,
    ));
    let settled = session.render().only(CLIENT);
    session.ack(CLIENT, settled.seq);
    assert!(!settled.app_keys.unwrap().unsettled);

    session.catch_up(CLIENT);
    session.taken(CLIENT, None);
    let other_session = session.report(CLIENT);
    assert_eq!((other_session.keys, other_session.unsettled), (None, true));
    session.taken(CLIENT, Some(keys('g')));
    let report = session.report(CLIENT);
    assert_eq!((report.keys, report.unsettled), (Some(keys('g')), false));
}

impl Session {
    /// The client is in the nested session of the first terminal, which gets its keys.
    fn enter_nested_session(&mut self) {
        let guest = PaneId::Terminal(TerminalId::new(1));
        let screen = &mut self.paced.screen;
        let tab = screen.get_active_tab_mut(CLIENT).unwrap();
        tab.focus_pane_with_id(guest, false, false, CLIENT).unwrap();
        screen.handle_nested_session_message_from_pane(guest, guest_announce_message());
        screen.focus_guest_session(CLIENT);
        assert_eq!(self.passthrough(), [(guest, true)]);
        self.taken(CLIENT, None);
        self.catch_up(CLIENT);
    }

    /// The panes that the server heard of, and whether another session in them gets the keys.
    fn passthrough(&self) -> Vec<(PaneId, bool)> {
        let heard = self.paced.to_server.try_iter();
        heard
            .filter_map(|(instruction, _)| match instruction {
                ServerInstruction::KeyPassthroughChanged(CLIENT, _, pane, passes, _, _) => {
                    Some((pane, passes))
                },
                _ => None,
            })
            .collect()
    }

    /// The server hears that the nested session no longer gets the keys, and the window gets them.
    #[track_caller]
    fn expect_keys_for_the_app(&mut self, how: &str) {
        assert_eq!(
            self.passthrough(),
            [(PaneId::Terminal(TERMINAL), false)],
            "{how}"
        );
        self.taken(CLIENT, Some(keys('g')));
        self.ask(CLIENT, 1, AppKeysRequest::Settle, false);
        assert_eq!(self.serve(), [1], "{how}");
        let sent = self.render().only(CLIENT);
        self.ack(CLIENT, sent.seq);
        let report = sent.app_keys.unwrap();
        assert_eq!((report.handled, report.unsettled), (1, false), "{how}");
        assert_eq!(
            (report.focus, report.keys),
            (Some(APP), Some(keys('g'))),
            "{how}"
        );
    }
}

/// The focus can come from a nested session to an app without a key or a click in the session.
#[test]
fn an_app_that_gets_the_focus_takes_the_keys_from_a_nested_session() {
    use yinz_bus::screen_target::TabTarget;
    let app = PaneId::Terminal(TERMINAL);
    let mut session = Session::with_app();
    session.enter_nested_session();
    session.instruct(ScreenInstruction::FocusPaneWithId(
        app, false, false, CLIENT, None,
    ));
    session.expect_keys_for_the_app("a click of the window");

    let mut session = Session::with_keys();
    session.enter_nested_session();
    session.open_app();
    session.expect_keys_for_the_app("a new app");

    let mut session = Session::with_app();
    let tab = session.paced.screen.get_active_tab_mut(CLIENT).unwrap();
    tab.toggle_pane_embed_or_floating(CLIENT).unwrap();
    tab.toggle_floating_panes(Some(CLIENT), None, None).unwrap();
    session.enter_nested_session();
    session.instruct(ScreenInstruction::ToggleFloatingPanes {
        tab: TabTarget::Focused(CLIENT),
        default_shell: None,
        completion: None,
    });
    session.expect_keys_for_the_app("floating panes that come back");
}
