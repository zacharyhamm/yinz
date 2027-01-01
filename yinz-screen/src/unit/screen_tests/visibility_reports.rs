//! Visibility reports (mode 2033): a program hears when no attached client shows its pane.

use super::*;
use crate::screen::visibility::{REATTACH_WAIT, SETTLE_TIME};
use std::time::{Duration, Instant};
use yinz_types::data::OverlayPlacement;
use yinz_types::internal_ids::TabNumber;
use yinz_types::session_migration::{SessionMigrationInventory, SessionMigrationMap};

const FIRST: ClientId = ClientId::new(1);
const SECOND: ClientId = ClientId::new(2);
const WATCHER: ClientId = ClientId::new(7);
const SIZE: Size = Size { cols: 80, rows: 24 };
const VISIBLE: &str = "\x1b[?999;1n";
const HIDDEN: &str = "\x1b[?999;2n";

fn pane(id: u32) -> PaneId {
    PaneId::Terminal(TerminalId::new(id))
}

/// The clock only moves by [`Fixture::wait`], so nothing settles while a test is slow.
struct Fixture {
    screen: Screen,
    pty: Receiver<(PtyWriteInstruction, ErrorContext)>,
    to_screen: Receiver<(ScreenInstruction, ErrorContext)>,
    now: Instant,
}

/// Terminal 1 in the first tab and terminal 2 in the second. The first client shows the first tab.
fn fixture() -> Fixture {
    let mut bus = test_screen_bus(FakeInputOutput::default());
    let (to_pty_writer, pty) = channels::unbounded();
    bus.senders.to_pty_writer = Some(SenderWithContext::new(to_pty_writer));
    let (to_screen, screen_rx) = channels::unbounded();
    bus.senders.to_screen = Some(SenderWithContext::new(to_screen));
    let mut screen = screen_with_bus(SIZE, bus, test_screen_config());
    new_tab(&mut screen, 1, TabId::new(0));
    new_tab(&mut screen, 2, TabId::new(1));
    let mut fixture = Fixture {
        screen,
        pty,
        to_screen: screen_rx,
        now: Instant::now(),
    };
    fixture.show_tab(1, FIRST);
    fixture
}

impl Fixture {
    /// What the screen thread does after each instruction.
    fn settle(&mut self) {
        self.screen.reconcile_visibility(self.now);
    }

    fn wait(&mut self, time: Duration) {
        self.now += time;
        self.screen.expire_visibility_waits(self.now);
    }

    /// Output of a program. The queries in it reach the screen as later instructions.
    fn feed(&mut self, id: u32, bytes: &[u8]) {
        self.screen
            .tab_containing_pane_mut(pane(id))
            .unwrap()
            .handle_pty_bytes(TerminalId::new(id), bytes.to_vec())
            .unwrap();
        self.screen
            .reconcile_visibility_after_output(pane(id), self.now);
        while let Ok((instruction, _)) = self.to_screen.try_recv() {
            if let ScreenInstruction::ForwardHostQuery { pane_id, query } = instruction {
                self.screen.forward_host_query(pane_id, query);
                self.settle();
            }
        }
    }

    /// What the program in `id` read since the last time this was asked for any program.
    fn read(&self, id: u32) -> String {
        self.pty
            .try_iter()
            .filter_map(|(instruction, _)| match instruction {
                PtyWriteInstruction::Write(bytes, terminal, _)
                    if terminal == TerminalId::new(id) =>
                {
                    Some(String::from_utf8(bytes).unwrap())
                },
                _ => None,
            })
            .collect()
    }

    fn query(&mut self, id: u32) -> String {
        self.read(id);
        self.feed(id, b"\x1b[?998n");
        self.read(id)
    }

    /// What the program in `id` reads once the present state has settled.
    fn settled(&mut self, id: u32) -> String {
        self.settle();
        assert_eq!(self.read(id), "", "nothing is reported before it settles");
        self.wait(SETTLE_TIME);
        let read = self.read(id);
        self.wait(SETTLE_TIME);
        assert_eq!(self.read(id), "", "and then it is reported once");
        assert!(self.screen.visibility_deadline().is_none());
        read
    }

    fn show_tab(&mut self, number: u32, client: ClientId) {
        self.screen
            .go_to_tab(TabNumber::new(number), client)
            .unwrap();
        self.settle();
    }

    fn tab(&mut self) -> &mut crate::tab::Tab {
        self.screen.core.tabs.get_mut(&TabId::new(0)).unwrap()
    }

    fn add_pane(&mut self, id: u32, placement: NewPanePlacement) {
        self.tab()
            .new_pane(
                pane(id),
                None,
                None,
                false,
                true,
                placement,
                Some(FIRST),
                None,
            )
            .unwrap();
        self.settle();
    }
}

#[test]
fn visibility_reports_follow_a_tab_switch() {
    let mut fixture = fixture();
    fixture.feed(1, b"\x1b[?2033h");
    assert_eq!(fixture.settled(1), "", "setting the mode reports nothing");
    fixture.show_tab(2, FIRST);
    assert_eq!(fixture.settled(1), HIDDEN);
    fixture.show_tab(1, FIRST);
    assert_eq!(fixture.settled(1), VISIBLE);

    fixture.feed(1, b"\x1b[?2033l");
    fixture.show_tab(2, FIRST);
    assert_eq!(fixture.settled(1), "", "the mode is off");
}

#[test]
fn visibility_reports_skip_a_quick_tab_switch_and_return() {
    let mut fixture = fixture();
    fixture.feed(1, b"\x1b[?2033h");
    for _ in 0..3 {
        fixture.show_tab(2, FIRST);
        fixture.wait(SETTLE_TIME / 2);
        fixture.show_tab(1, FIRST);
        // Long enough for the first switch to have settled, had it lasted.
        fixture.wait(SETTLE_TIME / 2);
    }
    assert_eq!(fixture.settled(1), "");
}

#[test]
fn visibility_reports_answer_queries_with_the_mode_on_or_off() {
    let mut fixture = fixture();
    for mode in [&b""[..], b"\x1b[?2033h"] {
        fixture.feed(1, mode);
        fixture.feed(2, mode);
        assert_eq!(fixture.query(1), VISIBLE);
        assert_eq!(fixture.query(2), HIDDEN);
        assert_eq!(fixture.settled(1), "");
        assert_eq!(fixture.settled(2), "");
    }
    // The reply keeps its place among the others.
    fixture.read(2);
    fixture.feed(2, b"\x1b[5n\x1b[?998n\x1b[?996n\x1b[5n");
    assert_eq!(
        fixture.read(2),
        format!("\x1b[0n{HIDDEN}\x1b[?997;1n\x1b[0n")
    );
}

#[test]
fn visibility_reports_correct_an_answer_from_before_the_mode_was_set() {
    let mut fixture = fixture();
    assert_eq!(fixture.query(2), HIDDEN);
    fixture.show_tab(2, FIRST);
    assert_eq!(fixture.settled(2), "");
    fixture.feed(2, b"\x1b[?2033h");
    assert_eq!(fixture.settled(2), VISIBLE);
}

#[test]
fn visibility_reports_correct_an_answer_from_before_the_state_settled() {
    let mut fixture = fixture();
    fixture.feed(1, b"\x1b[?2033h");
    fixture.show_tab(2, FIRST);
    assert_eq!(fixture.query(1), HIDDEN);
    fixture.show_tab(1, FIRST);
    assert_eq!(
        fixture.settled(1),
        VISIBLE,
        "the program was told that it is hidden"
    );
}

#[test]
fn visibility_reports_consider_every_client() {
    let mut fixture = fixture();
    fixture.feed(1, b"\x1b[?2033h");
    fixture.feed(2, b"\x1b[?2033h");
    fixture.screen.add_client(SECOND).unwrap();
    fixture.show_tab(2, SECOND);
    fixture.wait(SETTLE_TIME);
    assert_eq!(fixture.read(2), VISIBLE);
    assert_eq!(fixture.query(1), VISIBLE);

    fixture.show_tab(2, FIRST);
    assert_eq!(fixture.settled(1), HIDDEN);
    fixture.show_tab(1, SECOND);
    assert_eq!(fixture.settled(1), VISIBLE);
    assert_eq!(fixture.query(2), VISIBLE);
}

#[test]
fn visibility_reports_when_the_last_client_detaches_and_returns() {
    let mut fixture = fixture();
    fixture.feed(1, b"\x1b[?2033h");
    fixture.screen.remove_client(FIRST).unwrap();
    assert_eq!(fixture.settled(1), HIDDEN);
    fixture.screen.add_client(SECOND).unwrap();
    assert_eq!(fixture.settled(1), VISIBLE);
}

#[test]
fn visibility_reports_count_watchers_even_after_the_followed_client_left() {
    let mut fixture = fixture();
    fixture.feed(1, b"\x1b[?2033h");
    fixture.feed(2, b"\x1b[?2033h");
    fixture.screen.set_followed_client(FIRST).unwrap();
    fixture.screen.add_watcher_client(WATCHER).unwrap();
    fixture.screen.remove_client(FIRST).unwrap();
    assert_eq!(fixture.settled(1), "", "the watcher still sees this tab");
    assert_eq!(fixture.query(2), HIDDEN);
    fixture.screen.remove_watcher_client(WATCHER);
    assert_eq!(fixture.settled(1), HIDDEN);
}

#[test]
fn visibility_reports_cover_collapsed_stack_members() {
    for stack_list in [false, true] {
        let mut fixture = fixture();
        fixture.screen.core.stacked_pane_list.set(stack_list);
        fixture.feed(1, b"\x1b[?2033h");
        fixture.add_pane(
            3,
            NewPanePlacement::Stacked {
                pane_id_to_stack_under: None,
                borderless: None,
            },
        );
        assert_eq!(fixture.tab().has_stack_lists(), stack_list);
        assert_eq!(fixture.settled(1), HIDDEN, "stack list: {stack_list}");
        fixture
            .tab()
            .focus_pane_with_id(pane(1), false, false, FIRST)
            .unwrap();
        assert_eq!(fixture.settled(1), VISIBLE, "stack list: {stack_list}");
        assert_eq!(fixture.query(3), HIDDEN, "stack list: {stack_list}");
    }
}

#[test]
fn visibility_reports_cover_hidden_floating_panes() {
    let mut fixture = fixture();
    fixture.feed(1, b"\x1b[?2033h");
    fixture.add_pane(3, NewPanePlacement::Floating(None));
    fixture.feed(3, b"\x1b[?2033h");
    assert_eq!(
        fixture.settled(1),
        "",
        "neither losing focus nor an ordinary floating pane hides a pane"
    );
    fixture.tab().hide_floating_panes();
    assert_eq!(fixture.settled(3), HIDDEN);
    fixture.tab().show_floating_panes();
    assert_eq!(fixture.settled(3), VISIBLE);
}

#[test]
fn visibility_reports_cover_panes_behind_a_fullscreen_pane() {
    for covers_ui in [false, true] {
        let placements = [
            NewPanePlacement::default(),
            NewPanePlacement::Floating(None),
            NewPanePlacement::Overlay(OverlayPlacement::dismissible(None)),
        ];
        for placement in placements {
            let what = format!("{placement:?}, covers the UI: {covers_ui}");
            let mut fixture = fixture();
            fixture.feed(1, b"\x1b[?2033h");
            fixture.add_pane(3, placement);
            fixture.feed(3, b"\x1b[?2033h");
            assert_eq!(fixture.settled(1), "", "{what}");
            fixture.tab().toggle_fullscreen_of(pane(3), covers_ui);
            assert_eq!(fixture.settled(1), HIDDEN, "{what}");
            assert_eq!(fixture.query(3), VISIBLE, "{what}");
            fixture.tab().toggle_fullscreen_of(pane(3), covers_ui);
            assert_eq!(fixture.settled(1), VISIBLE, "{what}");
        }
    }
}

#[test]
fn visibility_reports_see_through_a_translucent_fullscreen_overlay() {
    let mut fixture = fixture();
    fixture.add_pane(3, NewPanePlacement::Floating(None));
    fixture.add_pane(
        4,
        NewPanePlacement::Overlay(OverlayPlacement::dismissible(None)),
    );
    fixture.tab().toggle_fullscreen_of(pane(4), false);
    assert_eq!(fixture.query(1), HIDDEN);
    assert_eq!(fixture.query(3), HIDDEN);
    fixture.tab().update_background_opacity(80);
    fixture
        .tab()
        .set_overlay_background_opacity(pane(4), 80)
        .unwrap();
    assert_eq!(fixture.query(1), VISIBLE);
    assert_eq!(fixture.query(3), VISIBLE);
}

#[test]
fn visibility_reports_cover_suppressed_panes() {
    let mut fixture = fixture();
    fixture.add_pane(3, NewPanePlacement::default());
    fixture.feed(1, b"\x1b[?2033h");
    fixture.tab().suppress_pane(pane(1), Some(FIRST));
    assert_eq!(fixture.settled(1), HIDDEN);
}

/// The session as a replacement server has it once it took over from another: the client of the
/// old server is not attached yet.
fn replaced(fixture: &mut Fixture) -> (SessionMigrationInventory, SessionMigrationMap) {
    let (mut inventory, ..) = fixture.screen.migration_inventory(FIRST).unwrap();
    inventory.instance_id = uuid::Uuid::new_v4().to_string();
    let mapping = SessionMigrationMap {
        tabs: [0, 1].map(|id| (TabId::new(id), TabId::new(id))).to_vec(),
        panes: [1, 2].map(|id| (pane(id), pane(id))).to_vec(),
    };
    fixture.screen.remove_client(FIRST).unwrap();
    fixture
        .screen
        .restore_migration_focus(&inventory, &mapping)
        .unwrap();
    fixture.settle();
    (inventory, mapping)
}

#[test]
fn visibility_reports_wait_for_clients_to_return_after_a_live_update() {
    let mut fixture = fixture();
    fixture.feed(1, b"\x1b[?2033h");
    // Hidden, but told otherwise before the update.
    fixture.show_tab(2, FIRST);
    assert_eq!(fixture.query(2), VISIBLE);
    fixture.show_tab(1, FIRST);
    fixture.feed(2, b"\x1b[?2033h");
    let (inventory, mapping) = replaced(&mut fixture);
    fixture.wait(REATTACH_WAIT / 2);
    assert_eq!(fixture.read(1), "");
    assert_eq!(fixture.query(1), VISIBLE);

    let operation = uuid::Uuid::new_v4().to_string();
    fixture.screen.transfer.completed_migration = Some((operation.clone(), inventory, mapping));
    fixture.screen.add_client(SECOND).unwrap();
    fixture.settle();
    let (reply, result) = crossbeam::channel::bounded(1);
    fixture
        .screen
        .session_migration(yinz_bus::migration::ScreenRequest::RestoreClient {
            operation,
            source: FIRST,
            destination: SECOND,
            reply,
        });
    result.try_recv().unwrap().unwrap();
    fixture.settle();
    fixture.wait(SETTLE_TIME);
    let reports: Vec<_> = fixture
        .pty
        .try_iter()
        .filter_map(|(instruction, _)| match instruction {
            PtyWriteInstruction::Write(bytes, terminal, _) => {
                Some((terminal.get(), String::from_utf8(bytes).unwrap()))
            },
            _ => None,
        })
        .collect();
    assert_eq!(reports, [(2, HIDDEN.to_owned())]);
    assert!(fixture.screen.visibility_deadline().is_none());
}

#[test]
fn visibility_reports_stop_waiting_for_clients_that_never_return() {
    let mut fixture = fixture();
    fixture.feed(1, b"\x1b[?2033h");
    replaced(&mut fixture);
    fixture.wait(REATTACH_WAIT - SETTLE_TIME);
    assert_eq!(fixture.read(1), "");
    fixture.wait(SETTLE_TIME);
    assert_eq!(fixture.settled(1), HIDDEN);
}

#[test]
fn visibility_reports_pause_while_a_pane_moves_to_another_server() {
    let mut fixture = fixture();
    fixture.feed(1, b"\x1b[?2033h");
    fixture
        .tab()
        .get_terminal_mut(pane(1))
        .unwrap()
        .set_warp_pending(true);
    fixture.show_tab(2, FIRST);
    assert_eq!(fixture.settled(1), "", "the report would be lost");
    fixture
        .tab()
        .get_terminal_mut(pane(1))
        .unwrap()
        .set_warp_pending(false);
    assert_eq!(fixture.settled(1), HIDDEN, "the move failed");
}
