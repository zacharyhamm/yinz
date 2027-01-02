//! The placeholder panes for apps that run on a client's computer (#1665).
use super::*;
use crate::screen::{
    app_panes::can_move_panes, thread_main::PendingEvents, LayoutPurpose, TabLayoutPanes,
};
use yinz_bus::migration::ScreenRequest;
use yinz_terminal::output::{AppTerminals, NativeRenderState};
use yinz_types::{
    app_pane::{AppPane, AppPaneId, AppPaneRequest},
    data::{NewPanePlacement, WarpPlacement},
    input::command::RunCommand,
    render_negotiation::APP_PANES,
    session_manifest::PaneLayoutManifest,
};

const OWNER: ClientId = ClientId::new(1);
const VIEWER: ClientId = ClientId::new(2);
const OLD: ClientId = ClientId::new(3);
const APP: AppPaneId = AppPaneId::new(7);
const TAB: TabId = TabId::new(0);
/// The terminal that the pty thread gives the app's pane.
const TERMINAL: TerminalId = TerminalId::new(50);
const PANE: PaneId = PaneId::Terminal(TERMINAL);

struct Fixture {
    screen: Screen,
    pending: PendingEvents,
    pty: Receiver<(PtyInstruction, ErrorContext)>,
    input: Receiver<(PtyWriteInstruction, ErrorContext)>,
    _server: ServerReceiver,
}

/// Terminal 1 in the first tab and terminal 2 in the second. Everyone is in the first one.
fn fixture() -> Fixture {
    let mut bus = test_screen_bus(FakeInputOutput::default());
    let (to_pty, pty) = channels::unbounded();
    bus.senders.to_pty = Some(SenderWithContext::new(to_pty));
    let (to_pty_writer, input) = channels::unbounded();
    bus.senders.to_pty_writer = Some(SenderWithContext::new(to_pty_writer));
    let (to_server, server) = channels::unbounded();
    bus.senders.to_server = Some(SenderWithContext::new(to_server));
    let mut screen = screen_with_bus(Size { cols: 80, rows: 24 }, bus, test_screen_config());
    new_tab(&mut screen, 1, TAB);
    new_tab(&mut screen, 2, TabId::new(1));
    for (client, features) in [(OWNER, APP_PANES), (VIEWER, APP_PANES), (OLD, 0)] {
        if client != OWNER {
            screen.add_client(client).unwrap();
        }
        let mut state = NativeRenderState::default();
        state.agreement.features |= features;
        screen.core.native_render_clients.insert(client, state);
        screen
            .switch_active_tab(TabPosition::new(0), None, true, client)
            .unwrap();
    }
    let fixture = Fixture {
        screen,
        pending: PendingEvents::default(),
        pty,
        input,
        _server: server,
    };
    fixture.pty.try_iter().for_each(drop);
    fixture.input.try_iter().for_each(drop);
    fixture
}

impl Fixture {
    fn ask(&mut self, client: ClientId, request: AppPaneRequest) {
        self.screen
            .app_pane_request(client, request, &mut self.pending)
            .unwrap();
        self.screen.reconcile_app_panes();
    }

    fn open(&mut self, client: ClientId) {
        self.ask(client, AppPaneRequest::Open(AppPane::new(APP, "editor")));
    }

    fn reserved(&mut self, terminal: Option<TerminalId>) {
        self.screen
            .app_pane_reserved(APP, terminal, &mut self.pending)
            .unwrap();
        self.screen.reconcile_app_panes();
    }

    fn find(&mut self, client: ClientId, question: u64, apps: &[AppPaneId]) {
        let apps = apps.to_vec();
        self.ask(client, AppPaneRequest::Find { question, apps });
    }

    /// How often the pty thread was asked for a terminal since the last call.
    fn reservations(&self) -> usize {
        let asked = self.pty.try_iter().filter(
            |(event, _)| matches!(event, PtyInstruction::ReserveAppPane(app) if *app == APP),
        );
        asked.count()
    }

    fn answer(&self, client: ClientId) -> Option<&AppTerminals> {
        self.screen.core.native_render_clients[&client].app_panes()
    }

    #[track_caller]
    fn expect(&self, client: ClientId, question: u64, apps: &[(AppPaneId, Option<TerminalId>)]) {
        let terminals = apps.iter().copied().collect();
        let expected = AppTerminals {
            question,
            terminals,
        };
        assert_eq!(self.answer(client), Some(&expected));
    }

    fn with_app() -> Self {
        let mut fixture = fixture();
        fixture.open(OWNER);
        assert_eq!(fixture.reservations(), 1);
        fixture.reserved(Some(TERMINAL));
        fixture.expect(OWNER, 0, &[(APP, Some(TERMINAL))]);
        fixture
    }

    fn tab(&mut self, tab: TabId) -> &mut crate::tab::Tab {
        self.screen.core.tabs.get_mut(&tab).unwrap()
    }

    fn close(&mut self, pane: PaneId) {
        self.screen
            .close_pane_without_exit_hook(pane, None, None, None, &mut self.pending)
            .unwrap();
        self.screen.reconcile_app_panes();
    }
}

#[test]
fn app_pane_is_a_placeholder_in_which_nothing_runs() {
    let mut fixture = Fixture::with_app();
    let tab = fixture.tab(TAB);
    assert_eq!(tab.get_active_pane_id(OWNER), Some(PANE));
    let pane = tab.get_pane_with_id(PANE).unwrap();
    assert_eq!(pane.current_title(), "editor");
    let text = pane.dump_screen(true, None);
    assert!(text.contains("editor"), "{text}");
    assert!(text.contains("runs on a client's computer"), "{text}");
    let terminal = pane.terminal().unwrap();
    assert!(!terminal.is_held(), "no key starts it");
    assert!(pane.invoked_with().is_none());

    fixture.pty.try_iter().for_each(drop);
    let keys = [
        &b"\r"[..],
        b"\x03",
        b"\x1b",
        b"rm -rf /\r",
        b"\x1b[200~text\x1b[201~",
    ];
    for key in keys {
        fixture
            .tab(TAB)
            .write_to_active_terminal(&None, key.to_vec(), false, OWNER, None)
            .unwrap();
        fixture
            .tab(TAB)
            .write_to_pane_id(&None, key.to_vec(), false, PANE, None, None)
            .unwrap();
    }
    let written: Vec<_> = fixture
        .input
        .try_iter()
        .filter(|(event, _)| matches!(event, PtyWriteInstruction::Write(..)))
        .collect();
    assert!(written.is_empty(), "{written:?}");
    assert!(
        fixture.pty.try_recv().is_err(),
        "nothing was asked to start"
    );
    assert!(fixture.tab(TAB).has_pane_with_pid(&PANE));
}

/// A second request opens nothing, whoever sends it and wherever the pane is.
#[test]
fn app_pane_is_opened_once() {
    let mut fixture = fixture();
    fixture.open(OWNER);
    fixture.open(OWNER);
    fixture.open(VIEWER);
    assert_eq!(fixture.reservations(), 1);
    // It is on its way, which is not the same as missing.
    fixture.expect(OWNER, 0, &[]);
    fixture.reserved(Some(TERMINAL));
    fixture.expect(OWNER, 0, &[(APP, Some(TERMINAL))]);
    fixture.expect(VIEWER, 0, &[(APP, Some(TERMINAL))]);
    fixture.open(OWNER);
    fixture.find(OWNER, 1, &[APP]);
    assert_eq!(fixture.reservations(), 0);

    // No terminal for it.
    fixture.close(PANE);
    fixture.expect(OWNER, 1, &[(APP, None)]);
    fixture.open(OWNER);
    assert_eq!(fixture.reservations(), 1);
    fixture.reserved(None);
    fixture.expect(OWNER, 1, &[(APP, None)]);
}

#[test]
fn app_pane_is_known_only_to_windows_that_asked() {
    let mut fixture = Fixture::with_app();
    assert_eq!(fixture.answer(VIEWER), None);
    fixture.find(VIEWER, 4, &[AppPaneId::new(8)]);
    fixture.expect(VIEWER, 4, &[(AppPaneId::new(8), None)]);
    fixture.find(VIEWER, 5, &[APP]);
    fixture.expect(VIEWER, 5, &[(APP, Some(TERMINAL))]);
    fixture.find(VIEWER, 6, &[]);
    fixture.expect(VIEWER, 6, &[]);

    // It is there in every tab. A client of an older version cannot ask at all.
    fixture
        .screen
        .switch_active_tab(TabPosition::new(1), None, true, OWNER)
        .unwrap();
    fixture.screen.reconcile_app_panes();
    fixture.expect(OWNER, 0, &[(APP, Some(TERMINAL))]);
    // An editor of its text hides it, and a pane that is hidden is not a missing one.
    let editor = PaneId::Terminal(TerminalId::new(9));
    fixture
        .tab(TAB)
        .replace_pane_with_editor_pane(editor, PANE)
        .unwrap();
    fixture.find(OWNER, 1, &[APP]);
    fixture.expect(OWNER, 1, &[(APP, Some(TERMINAL))]);
    fixture.find(OLD, 1, &[APP]);
    fixture.ask(OLD, AppPaneRequest::Close(APP));
    assert_eq!(fixture.answer(OLD), None);
    assert!(fixture.tab(TAB).has_pane_with_pid(&PANE));

    // Nor a window that is gone.
    fixture.screen.remove_client(OWNER).unwrap();
    assert!(!fixture.screen.app_panes.questions.contains_key(&OWNER));
}

#[test]
fn app_pane_closes_with_its_app() {
    let mut fixture = Fixture::with_app();
    fixture.find(VIEWER, 2, &[APP]);
    fixture.ask(VIEWER, AppPaneRequest::Close(APP));
    assert!(!fixture.tab(TAB).has_pane_with_pid(&PANE));
    fixture.expect(OWNER, 0, &[(APP, None)]);
    fixture.expect(VIEWER, 2, &[(APP, None)]);
    // Nothing to close.
    fixture.ask(VIEWER, AppPaneRequest::Close(APP));

    // The app ended before its pane was there.
    fixture.open(OWNER);
    fixture.ask(OWNER, AppPaneRequest::Close(APP));
    fixture.reserved(Some(TERMINAL));
    assert!(!fixture.tab(TAB).has_pane_with_pid(&PANE));
    fixture.expect(OWNER, 0, &[(APP, None)]);
    let closed = fixture
        .pty
        .try_iter()
        .any(|(event, _)| matches!(event, PtyInstruction::ClosePane(pane, _) if pane == PANE));
    assert!(closed, "the terminal is free again");
}

/// Output comes often, and cannot move a pane.
#[test]
fn app_pane_reconciliation_skips_output() {
    assert!(!can_move_panes(&ScreenInstruction::Render));
    assert!(!can_move_panes(&ScreenInstruction::PtyBytes(
        TERMINAL,
        vec![]
    )));
    assert!(can_move_panes(&ScreenInstruction::ClosePane(
        PANE, None, None, None
    )));
}

/// Where the panes of a tab are in a layout: those that are tiled and those that float.
type Arrangement = (Vec<(PaneId, [usize; 4])>, Vec<PaneId>, bool);

fn arrangement(screen: &Screen, tab: TabId, purpose: LayoutPurpose) -> Arrangement {
    let TabLayoutPanes {
        tiled,
        floating,
        shows_only_apps,
        ..
    } = screen.tab_panes_for_layout(tab, &screen.core.tabs[&tab], false, purpose);
    let tiled = tiled.into_iter().map(|(id, pane)| {
        let geom = PaneLayoutManifest::from(pane).geom;
        let size = [geom.x, geom.y, geom.cols.as_usize(), geom.rows.as_usize()];
        (id, size)
    });
    (
        tiled.collect(),
        floating.into_iter().map(|(id, _)| id).collect(),
        shows_only_apps,
    )
}

#[test]
fn app_pane_leaves_no_trace_in_layouts() {
    let terminal = |id| PaneId::Terminal(TerminalId::new(id));
    for purpose in [LayoutPurpose::SessionSave, LayoutPurpose::Dump] {
        // Beside another pane, which then has all of the tab.
        let mut fixture = Fixture::with_app();
        let alone = (vec![(terminal(1), [0, 0, 80, 24])], vec![], false);
        assert_eq!(fixture.tab(TAB).get_tiled_panes().count(), 2);
        assert_eq!(arrangement(&fixture.screen, TAB, purpose), alone);

        // Floating, and hidden.
        fixture
            .tab(TAB)
            .toggle_pane_embed_or_floating(OWNER)
            .unwrap();
        assert_eq!(fixture.tab(TAB).get_floating_panes().count(), 1);
        assert_eq!(arrangement(&fixture.screen, TAB, purpose), alone);
        fixture
            .tab(TAB)
            .toggle_floating_panes(Some(OWNER), None, None)
            .unwrap();
        assert_eq!(arrangement(&fixture.screen, TAB, purpose), alone);

        // Nothing else is in the tab.
        fixture.close(terminal(1));
        assert!(fixture.tab(TAB).has_pane_with_pid(&PANE));
        assert!(arrangement(&fixture.screen, TAB, purpose).2);
        let metadata = fixture.screen.layout_metadata_for(None, None, purpose);
        let text = format!("{metadata:?}");
        assert!(!text.contains("\"editor\""), "{text}");
        assert!(!text.contains(&APP.to_string()), "{text}");
        assert!(!text.contains(&format!("{PANE:?}")), "{text}");
        assert_eq!(
            metadata.all_terminal_ids(),
            [TerminalId::new(2)],
            "the other tab"
        );
    }
}

#[test]
fn app_pane_leaves_no_trace_of_its_stack_in_layouts() {
    let terminal = |id| PaneId::Terminal(TerminalId::new(id));
    for list in [false, true] {
        let mut fixture = Fixture::with_app();
        fixture.screen.core.stacked_pane_list.set(list);
        let stacked = NewPanePlacement::Stacked {
            pane_id_to_stack_under: None,
            borderless: None,
        };
        fixture
            .tab(TAB)
            .new_pane(
                terminal(4),
                None,
                None,
                false,
                true,
                stacked,
                Some(OWNER),
                None,
            )
            .unwrap();
        // The app is the closed one and then the open one.
        for focused in [terminal(4), PANE] {
            fixture
                .tab(TAB)
                .focus_pane_with_id(focused, false, false, OWNER)
                .unwrap();
            let (tiled, floating, only) =
                arrangement(&fixture.screen, TAB, LayoutPurpose::SessionSave);
            let mut ids: Vec<_> = tiled.iter().map(|(id, _)| *id).collect();
            ids.sort();
            assert_eq!(ids, [terminal(1), terminal(4)], "{list} {focused:?}");
            assert!(floating.is_empty() && !only);
            let area: usize = tiled
                .iter()
                .map(|(_, [_, _, cols, rows])| cols * rows)
                .sum();
            assert_eq!(area, 80 * 24, "{list} {focused:?}: {tiled:?}");
        }
    }
}

/// The list of clients is no layout, and says where each of them is.
#[test]
fn app_pane_stays_in_the_list_of_clients() {
    let fixture = Fixture::with_app();
    let text = format!("{:?}", fixture.screen.client_list_metadata(None));
    assert!(text.contains(&format!("{PANE:?}")), "{text}");
}

#[test]
fn app_pane_is_taken_along_by_no_warp() {
    let mut fixture = Fixture::with_app();
    let stacked = NewPanePlacement::Stacked {
        pane_id_to_stack_under: None,
        borderless: None,
    };
    fixture.screen.core.stacked_pane_list.set(true);
    let companion = PaneId::Terminal(TerminalId::new(4));
    fixture
        .tab(TAB)
        .new_pane(
            companion,
            None,
            None,
            false,
            true,
            stacked,
            Some(OWNER),
            None,
        )
        .unwrap();
    fixture.pty.try_iter().for_each(drop);
    let refusal = "editor is an app on a client's computer";
    for pane in [PANE, companion] {
        fixture
            .tab(TAB)
            .focus_pane_with_id(pane, false, false, OWNER)
            .unwrap();
        fixture.pty.try_iter().for_each(drop);
        let (reply, answer) = yinz_bus::warp::pane_warp_reply();
        fixture
            .screen
            .warp_pane(
                true,
                true,
                true,
                true,
                Some(pane),
                yinz_types::internal_ids::SessionName::new("destination"),
                WarpPlacement::NewTab,
                OWNER,
                reply,
                std::time::Instant::now() + yinz_test_support::default_timeout(),
            )
            .unwrap();
        let refused = answer.try_recv().unwrap().map(drop).unwrap_err();
        assert!(refused.contains(refusal), "{pane:?}: {refused}");
    }
    let (reply, answer) = crossbeam::channel::bounded(1);
    fixture
        .screen
        .warp_tab(
            true,
            true,
            true,
            true,
            Some(TAB),
            OWNER,
            reply,
            std::time::Instant::now() + yinz_test_support::default_timeout(),
        )
        .unwrap();
    let refused = answer.try_recv().unwrap().map(drop).unwrap_err();
    assert!(refused.contains(refusal), "{refused}");
    assert!(fixture.pty.try_recv().is_err(), "nothing was released");
    assert!(fixture.tab(TAB).has_pane_with_pid(&PANE));
}

/// A server that does not know such a pane would start a shell in it.
#[test]
fn app_pane_update_needs_a_server_that_takes_it() {
    for supported in [false, true] {
        let mut fixture = Fixture::with_app();
        fixture.screen.remove_client(VIEWER).unwrap();
        fixture.screen.remove_client(OLD).unwrap();
        let directory = tempfile::tempdir().unwrap();
        let (reply, released) = channels::bounded(1);
        fixture.screen.session_migration(ScreenRequest::Release {
            operation: uuid::Uuid::new_v4().to_string(),
            snapshot: directory.path().join("session.json"),
            client: OWNER,
            deadline: std::time::Instant::now() + yinz_test_support::default_timeout(),
            forward_agent_reports: false,
            destination_pane_metadata: true,
            destination_app_panes: supported,
            reply,
        });
        assert_eq!(fixture.screen.transfer.migration.is_some(), supported);
        if supported {
            // The panes of a session that is on its way say nothing about the app.
            fixture.find(OWNER, 9, &[APP]);
            fixture.expect(OWNER, 0, &[(APP, Some(TERMINAL))]);
        } else {
            let refused = released.try_recv().unwrap().unwrap_err();
            assert!(
                refused.contains("does not support panes for apps"),
                "{refused}"
            );
        }
        assert!(fixture.tab(TAB).has_pane_with_pid(&PANE));
    }
}

/// The pane's state names the app, so the updated server finds it without being told.
#[test]
fn app_pane_moves_to_an_updated_server() {
    let fixture = Fixture::with_app();
    let pane = fixture.screen.core.tabs[&TAB]
        .get_pane_with_id(PANE)
        .unwrap();
    let held = pane.terminal().unwrap().held_for_warp().unwrap();
    assert_eq!(held.app, Some(AppPane::new(APP, "editor")));
    assert_eq!(held.command, RunCommand::default());
    let state = pane.terminal().unwrap().migration_state().unwrap();

    let mut next = self::fixture();
    next.reserved(None);
    add_pane_to_tab(&mut next.screen, TAB, PANE, false);
    let pane = next.tab(TAB).get_pane_with_id_mut(PANE).unwrap();
    pane.terminal_mut()
        .unwrap()
        .restore_migration_state(state)
        .unwrap();
    next.find(OWNER, 1, &[APP]);
    next.expect(OWNER, 1, &[(APP, Some(TERMINAL))]);
    // The window does not open it again, and could not.
    next.open(OWNER);
    assert_eq!(next.reservations(), 0);
}
