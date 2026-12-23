//! A key a terminal only passes on asks for no render: a pass for it would delay the one its
//! echo asks for. A key that changes what is on screen still does.

use super::*;
use crate::screen::thread_main::{process_instruction, EventLoopState};
use std::time::Instant;
use yinz_tab::tab::Tab;
use yinz_types::keys::{BareKey, KeyWithModifier};

const CLIENT: ClientId = ClientId::new(1);
const TERMINAL: TerminalId = TerminalId::new(1);

struct Typing {
    screen: Screen,
    state: EventLoopState,
    jobs: Receiver<(BackgroundJob, ErrorContext)>,
    to_server: ServerReceiver,
}

impl Typing {
    /// One terminal with `lines` lines of output, rendered.
    fn new(lines: usize) -> Self {
        let size = Size { cols: 80, rows: 20 };
        let (mut screen, _, to_server) =
            create_new_screen_with_capture(size, true, true, true, false);
        let (to_background_jobs, jobs) = channels::unbounded();
        screen.core.bus.senders.to_background_jobs =
            Some(SenderWithContext::new(to_background_jobs));
        new_tab(&mut screen, 1, TabId::new(0));
        let mut typing = Typing {
            screen,
            state: EventLoopState::default(),
            jobs,
            to_server,
        };
        let text: String = (0..lines).map(|n| format!("line {n}\r\n")).collect();
        typing.run(ScreenInstruction::PtyBytes(TERMINAL, text.into_bytes()));
        typing.settle();
        typing
    }

    fn run(&mut self, instruction: ScreenInstruction) {
        assert!(
            process_instruction(&mut self.screen, &mut self.state, instruction)
                .unwrap()
                .is_continue()
        );
    }

    /// Renders what is outstanding and forgets the jobs and frames so far.
    fn settle(&mut self) {
        for _ in 0..3 {
            self.run(ScreenInstruction::RenderToClients);
        }
        drain_background_jobs(&self.jobs);
        self.to_server.try_iter().for_each(drop);
    }

    fn tab(&mut self) -> &mut Tab {
        self.screen.get_active_tab_mut(CLIENT).unwrap()
    }

    /// Types a key the way the router delivers it. Returns whether it asked for a render.
    fn key(&mut self, key: BareKey, bytes: &[u8]) -> bool {
        if key != BareKey::Esc {
            self.run(ScreenInstruction::ResetAgentEscape(CLIENT));
        }
        self.run(ScreenInstruction::ClearScroll(None, CLIENT));
        self.run(ScreenInstruction::WriteCharacter(
            Some(KeyWithModifier::new(key)),
            bytes.to_vec(),
            false,
            CLIENT,
            None,
        ));
        drain_background_jobs(&self.jobs).contains(&BackgroundJob::RenderToClients)
    }

    fn letter(&mut self) -> bool {
        self.key(BareKey::Char('a'), b"a")
    }

    fn sends_a_frame(&mut self) -> bool {
        self.run(ScreenInstruction::RenderToClients);
        self.to_server.try_iter().any(|(instruction, _)| {
            matches!(instruction, ServerInstruction::Render(Some(output)) if output.values().any(|frame| !frame.is_empty()))
        })
    }
}

#[test]
fn a_key_passed_to_a_terminal_asks_for_no_render_but_its_echo_does() {
    let mut typing = Typing::new(5);
    assert!(!typing.letter());
    assert!(!typing.key(BareKey::Enter, b"\r"));
    assert!(!typing.sends_a_frame(), "the keys left nothing to draw");
    typing.run(ScreenInstruction::PtyBytes(TERMINAL, b"a".to_vec()));
    assert!(drain_background_jobs(&typing.jobs).contains(&BackgroundJob::RenderToClients));
    assert!(typing.sends_a_frame());
}

#[test]
fn text_from_a_client_asks_for_no_render_either() {
    let mut typing = Typing::new(5);
    typing.run(ScreenInstruction::TextFromClient("a".into(), CLIENT, None));
    assert!(!drain_background_jobs(&typing.jobs).contains(&BackgroundJob::RenderToClients));
}

#[test]
fn a_key_that_clears_a_selection_renders_once() {
    let mut typing = Typing::new(5);
    let pane = typing.tab().get_active_pane_mut(CLIENT).unwrap();
    pane.start_selection(&Position::new(1, 0), CLIENT);
    pane.update_selection(&Position::new(2, 3), CLIENT);
    pane.end_selection(&Position::new(2, 3), CLIENT);
    typing.settle();
    assert!(typing.letter());
    assert!(typing.sends_a_frame());
    typing.settle();
    assert!(!typing.letter());
}

#[test]
fn a_key_that_clears_a_search_renders_once() {
    for needle in ["line", "matches nothing"] {
        let mut typing = Typing::new(5);
        typing
            .tab()
            .update_search_term(needle.as_bytes().to_vec(), CLIENT);
        typing.settle();
        assert!(typing.letter(), "{needle}");
        typing.settle();
        assert!(!typing.letter(), "{needle}");
    }
}

#[test]
fn a_key_that_leaves_the_scrollback_renders_once() {
    let mut typing = Typing::new(100);
    typing.tab().scroll_active_terminal_up(CLIENT);
    typing.settle();
    assert!(typing.letter());
    typing.settle();
    assert!(!typing.letter());
}

#[test]
fn a_key_that_dismisses_the_escape_hint_renders() {
    let mut typing = Typing::new(5);
    typing.screen.core.agent_double_escape = true;
    let pane = PaneId::Terminal(TERMINAL);
    typing
        .tab()
        .insert_pending_agent_escape(CLIENT, pane, Instant::now());
    typing.settle();
    assert!(typing.letter());
    assert!(!typing.tab().has_pending_agent_escapes());
    typing.settle();
    assert!(!typing.letter());
}

#[test]
fn a_key_that_dismisses_the_resize_help_renders_once() {
    let mut typing = Typing::new(5);
    typing.run(ScreenInstruction::MouseEvent(
        MouseEvent::new_buttonless_motion(Position::new(5, 5)),
        CLIENT,
        None,
    ));
    typing.settle();
    assert!(typing.letter());
    typing.settle();
    assert!(!typing.letter());
}

#[test]
fn a_key_for_synced_panes_renders_if_any_of_them_changed() {
    let mut typing = Typing::new(5);
    let other = PaneId::Terminal(TerminalId::new(2));
    add_pane_to_tab(&mut typing.screen, TabId::new(0), other, false);
    typing.tab().toggle_sync_panes_is_active();
    typing.settle();
    assert!(!typing.letter());
    for pane in [PaneId::Terminal(TERMINAL), other] {
        let pane = typing.tab().get_pane_with_id_mut(pane).unwrap();
        pane.start_selection(&Position::new(0, 0), CLIENT);
        pane.end_selection(&Position::new(0, 3), CLIENT);
        typing.settle();
        assert!(typing.letter());
        typing.settle();
        assert!(!typing.letter());
    }
}

#[test]
fn a_key_for_a_plugin_still_renders() {
    let mut typing = Typing::new(5);
    let plugin = PaneId::Plugin(crate::PluginId::new(77));
    add_pane_to_tab(&mut typing.screen, TabId::new(0), plugin, true);
    typing
        .tab()
        .focus_pane_with_id(plugin, false, false, CLIENT)
        .unwrap();
    typing.settle();
    assert_eq!(typing.tab().get_active_pane_id(CLIENT), Some(plugin));
    assert!(typing.letter());
}

#[test]
fn a_render_pass_reports_its_end() {
    use yinz_bus::render_pacing::{RenderTurn, REPAINT_DELAY};
    let mut typing = Typing::new(5);
    let pacing = typing.screen.core.bus.senders.render_pacing.clone();
    let before = tokio::time::Instant::now();
    assert_eq!(pacing.turn(before), RenderTurn::Send);
    typing.run(ScreenInstruction::RenderToClients);
    let after = tokio::time::Instant::now();
    assert!(pacing.request(before));
    // In flight, the request would be due `REPAINT_DELAY` after `before`.
    assert_eq!(
        pacing.turn(before),
        RenderTurn::Wait(before + REPAINT_DELAY)
    );
    assert_eq!(pacing.turn(before + REPAINT_DELAY), RenderTurn::Send);
    pacing.pass_finished(before);
    assert!(pacing.request(after + REPAINT_DELAY));
    assert_eq!(
        pacing.turn(after + REPAINT_DELAY),
        RenderTurn::Wait(after + REPAINT_DELAY + yinz_bus::render_pacing::REPAINT_QUIET_PERIOD)
    );
}
