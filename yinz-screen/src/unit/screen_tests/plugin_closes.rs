//! Closes a plugin asks for (`CloseTerminalPane`, `ClosePluginPane`, `CloseMultiplePanes`). The
//! plugin host sends only the screen instruction, so the screen must have the pty thread free
//! whatever the id names: a terminal's process, or a plugin, which the pty thread unloads.

use super::paneless_plugins::{answer, completion, headless_run, Completion, Harness, PLUGIN};
use super::*;
use tokio::sync::oneshot::error::TryRecvError;
use yinz_bus::pty::ReplacedPane;

const TERMINAL: PaneId = PaneId::Terminal(TerminalId::new(1));
const UNPLACED: PaneId = PaneId::Terminal(TerminalId::new(2));
const PLUGIN_PANE: PaneId = PaneId::Plugin(PLUGIN);

/// The close as `yinz-routing` sends it for a plugin: no client, a completion and no status.
fn close(harness: &mut Harness, pane: PaneId) -> Completion {
    let (completion, rx) = completion();
    harness
        .screen
        .close_pane_from_instruction(pane, None, Some(completion), None, &mut harness.pending)
        .unwrap();
    rx
}

/// The panes the pty thread was asked to free since the last call.
fn freed(harness: &Harness) -> Vec<PaneId> {
    harness
        .pty_instructions()
        .into_iter()
        .filter_map(|instruction| match instruction {
            PtyInstruction::ClosePane(pane, _) => Some(pane),
            _ => None,
        })
        .collect()
}

fn place_terminal(harness: &mut Harness, pane: PaneId) {
    harness
        .screen
        .place_new_pane(
            pane,
            None,
            None,
            None,
            NewPanePlacement::default(),
            false,
            ClientTabIndexOrPaneId::ClientId(ClientId::new(1)),
            None,
            false,
            &mut harness.pending,
        )
        .unwrap();
}

fn assert_pending(rx: &mut Completion) {
    assert!(matches!(rx.try_recv(), Err(TryRecvError::Empty)));
}

#[test]
fn closing_a_placed_terminal_frees_it() {
    let mut harness = Harness::new();
    place_terminal(&mut harness, UNPLACED);
    freed(&harness);

    let rx = close(&mut harness, TERMINAL);

    assert_eq!(freed(&harness), [TERMINAL]);
    assert_eq!(answer(rx).error_message, None);
    assert!(harness.screen.tab_containing_pane(TERMINAL).is_none());
}

#[test]
fn closing_a_hidden_terminal_frees_it() {
    let mut harness = Harness::new();
    place_terminal(&mut harness, UNPLACED);
    harness
        .screen
        .tab_containing_pane_mut(TERMINAL)
        .unwrap()
        .suppress_pane(TERMINAL, None);
    freed(&harness);

    let rx = close(&mut harness, TERMINAL);

    assert_eq!(freed(&harness), [TERMINAL]);
    assert_eq!(answer(rx).error_message, None);
    assert!(harness.screen.tab_containing_pane(TERMINAL).is_none());
}

#[test]
fn closing_an_unplaced_terminal_frees_it_when_it_is_placed() {
    let mut harness = Harness::new();
    let (to_screen, screen): ChannelWithContext<ScreenInstruction> = channels::unbounded();
    harness.screen.core.bus.senders.to_screen = Some(SenderWithContext::new(to_screen));
    let mut rx = close(&mut harness, UNPLACED);
    assert_eq!(freed(&harness), []);
    assert_pending(&mut rx);

    place_terminal(&mut harness, UNPLACED);
    assert!(harness.screen.tab_containing_pane(UNPLACED).is_some());

    // The placement replays the close through the screen's own queue.
    let mut replayed = 0;
    for (instruction, _) in screen.try_iter() {
        if let ScreenInstruction::ClosePane(pane, client, completion, status) = instruction {
            replayed += 1;
            harness
                .screen
                .close_pane_from_instruction(pane, client, completion, status, &mut harness.pending)
                .unwrap();
        }
    }

    assert_eq!(replayed, 1);
    assert_eq!(freed(&harness), [UNPLACED]);
    assert_eq!(answer(rx).error_message, None);
    assert!(harness.screen.tab_containing_pane(UNPLACED).is_none());
}

#[test]
fn closing_the_last_terminal_keeps_a_selectable_plugin_alive() {
    let mut harness = Harness::new();
    assert!(harness.add_plugin(PLUGIN).0);
    freed(&harness);

    let rx = close(&mut harness, TERMINAL);
    assert_eq!(answer(rx).error_message, None);
    harness.screen.settle_tabs().unwrap();

    assert_eq!(freed(&harness), [TERMINAL]);
    assert!(harness.has_pane(PLUGIN));
    assert!(harness.screen.tab_containing_pane(TERMINAL).is_none());
}

#[test]
fn closing_a_placed_plugin_pane_unloads_it() {
    let mut harness = Harness::new();
    assert!(harness.add_plugin(PLUGIN).0);
    assert!(harness.has_pane(PLUGIN));
    freed(&harness);

    let rx = close(&mut harness, PLUGIN_PANE);

    assert_eq!(freed(&harness), [PLUGIN_PANE]);
    assert_eq!(answer(rx).error_message, None);
    assert!(!harness.has_pane(PLUGIN));
}

#[test]
fn closing_a_headless_plugin_unloads_it() {
    let mut harness = Harness::new();
    harness.paneless(PLUGIN);
    freed(&harness);

    let rx = close(&mut harness, PLUGIN_PANE);

    assert_eq!(freed(&harness), [PLUGIN_PANE]);
    assert_eq!(answer(rx).error_message, None);
}

#[test]
fn closing_a_plugin_nobody_placed_unloads_it_at_once() {
    // A load that failed before its declaration was read reports no pane, so nothing would
    // ever replay a close that only waited for one.
    let mut harness = Harness::new();

    let mut rx = close(&mut harness, PLUGIN_PANE);

    assert_eq!(freed(&harness), [PLUGIN_PANE]);
    assert_pending(&mut rx);

    harness.unloaded(PLUGIN, &mut HashMap::new());

    assert_eq!(answer(rx).error_message, None);
    assert!(harness.pending.waiting_for_pane.is_empty());
}

#[test]
fn closing_a_plugin_parked_for_a_client_unloads_it_at_once() {
    let mut harness = Harness::new();
    let (parked, parked_rx) = completion();
    harness
        .pending
        .waiting_for_client
        .push(ScreenInstruction::AddPlugin(Box::new(AddPluginRequest {
            should_float: Some(true),
            should_be_in_place: false,
            replaced: ReplacedPane::Suppress,
            run_plugin_or_alias: headless_run(),
            pane_title: None,
            tab_id: None,
            plugin_id: PLUGIN,
            pane_id_to_replace: None,
            cwd: None,
            start_suppressed: false,
            floating_pane_coordinates: None,
            should_focus_plugin: None,
            client_id: None,
            completion_tx: Some(parked),
            owned_tooltip: false,
            stated_overlay_placement: None,
        })));

    let rx = close(&mut harness, PLUGIN_PANE);

    assert_eq!(freed(&harness), [PLUGIN_PANE]);

    harness.unloaded(PLUGIN, &mut HashMap::new());

    assert_eq!(answer(rx).error_message, None);
    assert_eq!(
        answer(parked_rx).error_message.as_deref(),
        Some("plugin unloaded before its pane was placed")
    );
    assert!(harness.pending.waiting_for_client.is_empty());
    assert!(harness.pending.waiting_for_pane.is_empty());
}

#[test]
fn a_plugin_placed_between_its_close_and_its_unload_does_not_keep_its_pane() {
    let mut harness = Harness::new();
    let rx = close(&mut harness, PLUGIN_PANE);
    assert_eq!(freed(&harness), [PLUGIN_PANE]);

    // Queued before the plugin thread saw the unload.
    harness.add_plugin(PLUGIN);

    assert!(!harness.has_pane(PLUGIN));
    assert_eq!(answer(rx).error_message, None);

    harness.unloaded(PLUGIN, &mut HashMap::new());
    assert!(!harness.has_pane(PLUGIN));
    assert!(harness.pending.waiting_for_pane.is_empty());
}
