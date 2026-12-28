//! A key a terminal only passes on asks for no render: a pass for it would delay the one its
//! echo asks for. A key that changes what is on screen still does.

use super::*;
use crate::screen::thread_main::{process_instruction, EventLoopState};
use std::time::Instant;
use yinz_bus::render_pacing::{RenderTurn, REPAINT_DELAY, REPAINT_QUIET_PERIOD};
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

    /// Whether a render asked for by `instruction` on an idle screen waits only for the quiet
    /// period.
    fn next_pass_is_prompt(&mut self, instruction: ScreenInstruction) -> bool {
        let now = tokio::time::Instant::now();
        self.run(instruction);
        self.pass_is_prompt(now)
    }

    /// The same for output a terminal prints in answer to a key.
    fn pass_for_output_after_a_key_is_prompt(&mut self, pane: TerminalId, output: &[u8]) -> bool {
        self.settle();
        let now = tokio::time::Instant::now();
        assert!(!self.letter());
        self.run(ScreenInstruction::PtyBytes(pane, output.to_vec()));
        self.pass_is_prompt(now)
    }

    fn pass_is_prompt(&mut self, now: tokio::time::Instant) -> bool {
        let pacing = self.screen.core.bus.senders.render_pacing.clone();
        pacing.pass_finished(now - REPAINT_DELAY);
        assert!(pacing.request(now));
        let prompt = pacing.turn(now) == RenderTurn::Wait(now + REPAINT_QUIET_PERIOD);
        assert_eq!(pacing.turn(now + REPAINT_DELAY), RenderTurn::Send);
        prompt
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

/// Types into synced panes of which `hidden` is not on screen, although it draws what it gets.
fn assert_hidden_synced_pane_asks_for_no_render(typing: &mut Typing, hidden: TerminalId) {
    if !typing.tab().is_sync_panes_active() {
        typing.tab().toggle_sync_panes_is_active();
    }
    typing.settle();
    for _ in 0..3 {
        typing.run(ScreenInstruction::PtyBytes(hidden, b"a".to_vec()));
        typing.settle();
        let pane = typing
            .tab()
            .get_pane_with_id(PaneId::Terminal(hidden))
            .unwrap();
        assert!(pane.should_render(), "nothing draws a hidden pane");
        assert!(!typing.letter());
    }
}

#[test]
fn a_key_for_synced_panes_ignores_a_hidden_floating_pane() {
    let mut typing = Typing::new(5);
    let floating = TerminalId::new(2);
    let pane = PaneId::Terminal(floating);
    add_pane_to_tab(&mut typing.screen, TabId::new(0), pane, true);
    typing.tab().hide_floating_panes();
    assert_hidden_synced_pane_asks_for_no_render(&mut typing, floating);
    assert!(!typing.sends_a_frame(), "the key left nothing to draw");

    // Back on screen, it counts again.
    typing
        .tab()
        .toggle_floating_panes(Some(CLIENT), None, None)
        .unwrap();
    typing.settle();
    assert!(!typing.letter());
    let pane = typing.tab().get_pane_with_id_mut(pane).unwrap();
    pane.start_selection(&Position::new(0, 0), CLIENT);
    pane.end_selection(&Position::new(0, 3), CLIENT);
    typing.settle();
    assert!(typing.letter());
    typing.settle();
    assert!(!typing.letter());
}

#[test]
fn a_key_for_synced_panes_ignores_a_hidden_floating_plugin() {
    let mut typing = Typing::new(5);
    let plugin = PaneId::Plugin(crate::PluginId::new(77));
    add_pane_to_tab(&mut typing.screen, TabId::new(0), plugin, true);
    typing
        .tab()
        .focus_pane_with_id(plugin, false, false, CLIENT)
        .unwrap();
    typing.tab().toggle_sync_panes_is_active();
    typing.settle();
    assert!(typing.letter(), "a plugin on screen draws what it wants");
    typing.tab().hide_floating_panes();
    typing.settle();
    assert!(!typing.letter());
}

#[test]
fn a_key_for_synced_panes_ignores_hidden_stack_members() {
    // Collapsed to its title in a classic stack, and set aside entirely in a stack list.
    for stack_list in [false, true] {
        let mut typing = Typing::new(5);
        typing.screen.core.stacked_pane_list.set(stack_list);
        let placement = NewPanePlacement::Stacked {
            pane_id_to_stack_under: None,
            borderless: None,
        };
        typing
            .tab()
            .new_pane(
                PaneId::Terminal(TerminalId::new(2)),
                None,
                None,
                false,
                true,
                placement,
                Some(CLIENT),
                None,
            )
            .unwrap();
        assert_eq!(typing.tab().has_stack_lists(), stack_list);
        assert_hidden_synced_pane_asks_for_no_render(&mut typing, TERMINAL);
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
    let mut typing = Typing::new(5);
    let pacing = typing.screen.core.bus.senders.render_pacing.clone();
    assert_eq!(
        pacing.turn(tokio::time::Instant::now()),
        RenderTurn::Send,
        "a pass is in flight"
    );
    typing.run(ScreenInstruction::RenderToClients);
    let later = tokio::time::Instant::now() + REPAINT_DELAY;
    pacing.input_typed(later);
    assert!(pacing.request(later));
    // In flight, the request would be due `REPAINT_DELAY` after it was made.
    assert_eq!(
        pacing.turn(later),
        RenderTurn::Wait(later + REPAINT_QUIET_PERIOD)
    );
}

#[test]
fn only_what_follows_typed_input_is_drawn_promptly() {
    let mut typing = Typing::new(5);
    let output = || ScreenInstruction::PtyBytes(TERMINAL, b"output".to_vec());
    for typed in [
        ScreenInstruction::WriteCharacter(
            Some(KeyWithModifier::new(BareKey::Enter)),
            b"\r".to_vec(),
            false,
            CLIENT,
            None,
        ),
        ScreenInstruction::TextFromClient("a".into(), CLIENT, None),
        ScreenInstruction::PasteFromClient("a".into(), CLIENT, None),
    ] {
        assert!(typing.next_pass_is_prompt(typed));
        assert!(
            !typing.next_pass_is_prompt(output()),
            "the pass for the input was the one before"
        );
    }
    let resize = ScreenInstruction::RecomputeTabSize(CLIENT, Size { cols: 70, rows: 18 });
    assert!(!typing.next_pass_is_prompt(resize));
}

#[test]
fn a_redraw_that_answers_a_key_waits_for_its_rest() {
    let mut typing = Typing::new(5);
    for (output, prompt) in [
        (&b"a"[..], true),
        (b"\r\n\x1b[H\x1b[2J\x1b[3J", false),
        (b"a", true),
        (b"\x1b[?1049h", false),
        (b"\x1b[?1049l", false),
        (b"\x1b[?2026h\x1b[H\x1b[2Jframe\x1b[?2026l", true),
    ] {
        assert_eq!(
            typing.pass_for_output_after_a_key_is_prompt(TERMINAL, output),
            prompt,
            "{:?}",
            String::from_utf8_lossy(output)
        );
    }
}

#[test]
fn a_redraw_nobody_sees_does_not_delay_an_echo() {
    let clear = b"\x1b[H\x1b[2J";
    let other = TerminalId::new(2);
    let mut typing = Typing::new(5);
    add_pane_to_tab(
        &mut typing.screen,
        TabId::new(0),
        PaneId::Terminal(other),
        true,
    );
    typing.tab().hide_floating_panes();
    assert!(typing.pass_for_output_after_a_key_is_prompt(other, clear));
    typing
        .tab()
        .toggle_floating_panes(Some(CLIENT), None, None)
        .unwrap();
    assert!(!typing.pass_for_output_after_a_key_is_prompt(other, clear));

    // Nor does one in a tab no client is on.
    let mut typing = Typing::new(5);
    new_tab(&mut typing.screen, 2, TabId::new(1));
    assert!(typing.pass_for_output_after_a_key_is_prompt(TERMINAL, clear));
    assert!(!typing.pass_for_output_after_a_key_is_prompt(other, clear));
}

#[test]
fn a_pass_a_redraw_overtook_is_asked_for_again() {
    let mut typing = Typing::new(5);
    let pacing = typing.screen.core.bus.senders.render_pacing.clone();
    typing.run(ScreenInstruction::PtyBytes(TERMINAL, b"\r\n".to_vec()));
    // Its deadline cannot pass while the test runs.
    let requested = tokio::time::Instant::now() + std::time::Duration::from_secs(60);
    assert!(pacing.request(requested));
    assert_eq!(pacing.turn(requested + REPAINT_DELAY), RenderTurn::Send);
    typing.run(ScreenInstruction::PtyBytes(
        TERMINAL,
        b"\x1b[H\x1b[2J".to_vec(),
    ));
    drain_background_jobs(&typing.jobs);
    assert!(!typing.sends_a_frame(), "it would show the empty screen");
    assert!(drain_background_jobs(&typing.jobs).contains(&BackgroundJob::RenderToClients));
    typing.run(ScreenInstruction::PtyBytes(TERMINAL, b"text".to_vec()));
    assert!(pacing.request(requested));
    assert_eq!(pacing.turn(requested + REPAINT_DELAY), RenderTurn::Send);
    assert!(typing.sends_a_frame(), "the pass is for the redraw");
}

#[test]
fn resuming_after_a_host_query_repaints_buffered_text_without_another_keystroke() {
    let pane_id = PaneId::Terminal(TERMINAL);
    for forwarded_reply in [true, false] {
        let mut typing = Typing::new(1);
        typing
            .tab()
            .get_pane_with_id_mut(pane_id)
            .unwrap()
            .terminal_mut()
            .unwrap()
            .arm_forward_pause();
        let token = typing.screen.forward_host_query(pane_id, bg_query());
        typing.run(ScreenInstruction::PtyBytes(
            TERMINAL,
            b"after-reply".to_vec(),
        ));
        // Flush the pass requested by PtyBytes while the bytes are still queued.
        typing.settle();

        let reply_bytes = b"\x1b]11;rgb:1111/2222/3333\x1b\\".to_vec();
        let resume = if forwarded_reply {
            ScreenInstruction::ForwardedReplyFromHost { token, reply_bytes }
        } else {
            ScreenInstruction::ResumePaneAfterForward {
                pane_id,
                reply_bytes,
            }
        };
        typing.run(resume);
        assert!(drain_background_jobs(&typing.jobs).contains(&BackgroundJob::RenderToClients));
        typing.run(ScreenInstruction::RenderToClients);
        let frames: Vec<_> = typing
            .to_server
            .try_iter()
            .map(|(instruction, _)| instruction)
            .collect();
        let snapshots = take_snapshots_and_cursor_coordinates_from_render_events(
            frames.iter(),
            Size { cols: 80, rows: 20 },
        );
        assert!(
            snapshots
                .iter()
                .any(|(_, frame)| frame.contains("after-reply")),
            "{snapshots:?}"
        );
    }
}
