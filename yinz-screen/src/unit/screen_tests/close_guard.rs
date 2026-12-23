//! `SetPaneCloseGuard`: a plugin's guard on a terminal refuses every request to close it, and
//! nothing else. Each test drives the instruction or screen method that a real request reaches.

use super::agent_control::{
    close_completed, finish_paste, hook, identified_prompt, manage_web_agent, prompt, replies,
    report, report_kind, setup, wait_submission, web_agents_reference, web_agents_snapshot, PANE,
};
use super::overlays::{open_overlay_plugin, popup_coordinates};
use super::paneless_plugins::{
    answer, completion, mount_compact_tooltip, release_tooltip_tab_terminals, Answers, Completion,
    Harness, CLIENT, PLUGIN,
};
use super::*;
use crate::background_jobs::BackgroundJob;
use crate::screen::thread_main::{process_instruction, EventLoopState};
use crate::PluginId;
use std::time::{Duration, Instant};
use yinz_types::agent::control::AgentOutcome;
use yinz_types::input::actions::Action;
use yinz_types::internal_ids::{SupervisorId, TabNumber};
use yinz_types::multipane::{MultipaneDirection, MultipaneOperation, MultipaneSplit};
use yinz_types::pane_tabs::{PaneTabDescriptor, PaneTabsCommand, PaneTabsLayout};

const TAB: TabId = TabId::new(0);
const GUARDED: TerminalId = TerminalId::new(1);
const GUARDED_PANE: PaneId = PaneId::Terminal(GUARDED);
const OTHER: TerminalId = TerminalId::new(2);
const OTHER_PANE: PaneId = PaneId::Terminal(OTHER);
const GUARD: PluginId = PluginId::new(20);
const GENERATION: u64 = 5;
const REASON: &str = "Agent is still working";
const REFUSAL: &str = "Agent is still working (plugin_20)";

type Jobs = Receiver<(BackgroundJob, ErrorContext)>;

struct Fixture {
    harness: Harness,
    jobs: Jobs,
    state: EventLoopState,
}

/// Terminal 1, guarded, beside terminal 2.
fn guarded() -> Fixture {
    let mut fixture = unguarded();
    guard(&mut fixture.harness.screen, GUARDED);
    fixture
}

fn unguarded() -> Fixture {
    let mut harness = Harness::new();
    let (to_jobs, jobs) = channels::unbounded();
    harness.screen.core.bus.senders.to_background_jobs = Some(SenderWithContext::new(to_jobs));
    let mut fixture = Fixture {
        harness,
        jobs,
        state: EventLoopState::default(),
    };
    fixture.add_terminal(OTHER_PANE);
    fixture.freed();
    fixture
}

fn guard(screen: &mut Screen, terminal: TerminalId) {
    screen.set_pane_close_guard(GUARD, GENERATION, terminal, Some(REASON.into()));
}

impl Fixture {
    fn screen(&mut self) -> &mut Screen {
        &mut self.harness.screen
    }

    fn tab(&mut self) -> &mut crate::tab::Tab {
        self.harness.screen.core.tabs.get_mut(&TAB).unwrap()
    }

    fn add_terminal(&mut self, pane: PaneId) {
        self.tab()
            .new_pane(
                pane,
                None,
                None,
                false,
                true,
                NewPanePlacement::default(),
                Some(CLIENT),
                None,
            )
            .unwrap();
    }

    fn dispatch(&mut self, instruction: ScreenInstruction) {
        assert!(
            process_instruction(&mut self.harness.screen, &mut self.state, instruction)
                .unwrap()
                .is_continue()
        );
    }

    /// The panes the pty thread was asked to close since the last call.
    fn freed(&self) -> Vec<PaneId> {
        self.harness
            .pty_instructions()
            .into_iter()
            .flat_map(|instruction| match instruction {
                PtyInstruction::ClosePane(pane, _) => vec![pane],
                PtyInstruction::CloseTab(panes) => panes,
                _ => vec![],
            })
            .collect()
    }

    fn has(&self, pane: PaneId) -> bool {
        self.harness.screen.tab_containing_pane(pane).is_some()
    }

    /// The refusals drawn since the last call, with the panes they are drawn on.
    fn errors(&self) -> Vec<(Vec<PaneId>, String)> {
        errors(&self.jobs)
    }

    /// Nothing closed, and the reason was drawn once, on `drawn_on`.
    #[track_caller]
    fn assert_refused(&self, drawn_on: &[PaneId]) {
        assert_eq!(self.errors(), [(drawn_on.to_vec(), REFUSAL.to_owned())]);
        assert_eq!(self.freed(), []);
        assert!(self.has(GUARDED_PANE));
    }

    fn close_by_id(&mut self, pane: PaneId) -> Completion {
        let (completion, rx) = completion();
        self.dispatch(ScreenInstruction::CloseFocus {
            target: PaneTarget::Pane(pane),
            completion: Some(completion),
        });
        rx
    }

    fn create_multipane(&mut self, children: [PaneId; 2]) {
        self.screen()
            .multipane_command(
                MultipaneOperation::Create {
                    children,
                    split: MultipaneSplit {
                        direction: MultipaneDirection::LeftRight,
                        ratio: 5000,
                    },
                    placement: OverlayPlacement::dismissible(Some(popup_coordinates())),
                    focus: Some(0),
                    min_cells: 0,
                },
                CLIENT,
            )
            .unwrap()
            .unwrap();
        self.freed();
    }

    fn mount_tabs(&mut self, pane: PaneId) -> yinz_types::pane_tabs::PaneTabsId {
        let tabs = ["Conversation", "Overview"]
            .map(|label| PaneTabDescriptor {
                metadata: Default::default(),
                label: label.into(),
                location: "yinz:fixture-plugin-for-tests".into(),
                configuration: BTreeMap::new(),
                initial_cwd: None,
            })
            .to_vec();
        let id = self
            .screen()
            .pane_tabs_command(
                PaneTabsCommand::Mount {
                    pane_id: pane,
                    layout: PaneTabsLayout { active: 0, tabs },
                    existing: 0,
                },
                CLIENT,
            )
            .unwrap()
            .unwrap()
            .id;
        self.freed();
        id
    }
}

fn errors(jobs: &Jobs) -> Vec<(Vec<PaneId>, String)> {
    drain_background_jobs(jobs)
        .into_iter()
        .filter_map(|job| match job {
            BackgroundJob::DisplayPaneError(None, panes, message) => Some((panes, message)),
            _ => None,
        })
        .collect()
}

#[track_caller]
fn assert_error(rx: Completion) {
    let result = answer(rx);
    assert_eq!(result.exit_status, Some(1));
    assert_eq!(result.error_message.as_deref(), Some(REFUSAL));
}

#[track_caller]
fn assert_success(rx: Completion) {
    let result = answer(rx);
    assert_eq!(result.error_message, None);
    assert_ne!(result.exit_status, Some(1));
}

/// Every request that answers a completion, by name.
const REQUESTS: [&str; 4] = ["focused", "id", "reference", "instruction"];

fn request(fixture: &mut Fixture, how: &str) -> Completion {
    let (completion, rx) = completion();
    let completion = Some(completion);
    let instruction = match how {
        "focused" => {
            fixture
                .tab()
                .focus_pane_with_id(GUARDED_PANE, false, false, CLIENT)
                .unwrap();
            ScreenInstruction::CloseFocus {
                target: PaneTarget::Focused(CLIENT),
                completion,
            }
        },
        "id" => ScreenInstruction::CloseFocus {
            target: PaneTarget::Pane(GUARDED_PANE),
            completion,
        },
        "reference" => {
            use yinz_bus::os_input_output::{TerminalSource, TerminalSourceRef};
            let reference = SupervisorId::new("0123456789abcdef");
            fixture.screen().core.bus.os_input = Some(Box::new(FakeInputOutput {
                pane_source: Arc::new(Mutex::new(Some(TerminalSource {
                    terminal_id: GUARDED,
                    reference: TerminalSourceRef::Supervisor(reference.clone()),
                }))),
                ..Default::default()
            }));
            ScreenInstruction::ClosePaneByRef(reference, completion)
        },
        _ => ScreenInstruction::ClosePane(GUARDED_PANE, None, completion, None),
    };
    fixture.dispatch(instruction);
    rx
}

#[test]
fn a_guard_refuses_each_request_until_it_is_withdrawn() {
    for how in REQUESTS {
        for withdrawal in [None, Some(" \n\t ".to_owned())] {
            let mut fixture = guarded();

            assert_error(request(&mut fixture, how));

            fixture.assert_refused(&[GUARDED_PANE]);

            fixture.dispatch(ScreenInstruction::SetPaneCloseGuard {
                plugin_id: GUARD,
                generation: GENERATION,
                pane_id: GUARDED,
                reason: withdrawal,
            });
            assert!(fixture.screen().core.pane_close_guards.is_empty());

            assert_success(request(&mut fixture, how));

            assert_eq!(fixture.freed(), [GUARDED_PANE], "{how}");
            assert_eq!(fixture.errors(), [], "{how}");
            assert!(!fixture.has(GUARDED_PANE), "{how}");
        }
    }
}

#[test]
fn a_close_replayed_after_placement_is_refused() {
    let mut fixture = guarded();
    let (completion, rx) = completion();

    crate::screen::replay_pending_plugin_events(
        fixture.screen(),
        vec![ScreenInstruction::ClosePane(
            GUARDED_PANE,
            None,
            Some(completion),
            None,
        )],
    )
    .unwrap();

    assert_error(rx);
    fixture.assert_refused(&[GUARDED_PANE]);
}

#[test]
fn every_plugin_has_to_withdraw_and_the_lowest_id_is_named() {
    let mut fixture = guarded();
    let first = PluginId::new(3);
    fixture
        .screen()
        .set_pane_close_guard(first, 9, GUARDED, Some("Merge in progress".into()));

    let result = answer(fixture.close_by_id(GUARDED_PANE));
    assert_eq!(
        result.error_message.as_deref(),
        Some("Merge in progress (plugin_3)")
    );
    fixture.errors();

    fixture
        .screen()
        .set_pane_close_guard(first, 9, GUARDED, None);
    assert_error(fixture.close_by_id(GUARDED_PANE));
    fixture.assert_refused(&[GUARDED_PANE]);

    fixture
        .screen()
        .set_pane_close_guard(GUARD, GENERATION, GUARDED, None);
    assert_success(fixture.close_by_id(GUARDED_PANE));
    assert!(!fixture.has(GUARDED_PANE));
}

#[test]
fn a_reason_is_replaced_and_kept_to_one_printable_line() {
    let mut fixture = guarded();
    fixture.screen().set_pane_close_guard(
        GUARD,
        GENERATION,
        GUARDED,
        Some(" two\u{1b}[31m\r\nlines\u{2028} ".into()),
    );

    let result = answer(fixture.close_by_id(GUARDED_PANE));

    assert_eq!(
        result.error_message.as_deref(),
        Some("two[31mlines (plugin_20)")
    );
}

#[test]
fn a_guard_on_a_pane_outside_the_session_is_ignored() {
    let mut fixture = unguarded();

    guard(fixture.screen(), TerminalId::new(99));

    assert!(fixture.screen().core.pane_close_guards.is_empty());
}

#[test]
fn a_held_pane_closes_despite_its_guard() {
    let mut fixture = guarded();
    fixture
        .tab()
        .hold_pane(GUARDED_PANE, Some(0), false, RunCommand::default());

    assert_success(fixture.close_by_id(GUARDED_PANE));

    assert_eq!(fixture.freed(), [GUARDED_PANE]);
    assert_eq!(fixture.errors(), []);
    assert!(!fixture.has(GUARDED_PANE));
    assert!(fixture.screen().core.pane_close_guards.is_empty());
}

#[test]
fn a_natural_exit_closes_a_guarded_pane_and_drops_its_guard() {
    let mut fixture = guarded();
    guard(fixture.screen(), OTHER);

    fixture.dispatch(ScreenInstruction::ClosePane(
        GUARDED_PANE,
        None,
        None,
        Some(0),
    ));

    assert!(!fixture.has(GUARDED_PANE));
    assert_eq!(fixture.errors(), []);
    let guards = &fixture.screen().core.pane_close_guards;
    let left: Vec<_> = guards[&(GUARD, GENERATION)].keys().copied().collect();
    assert_eq!(left, [OTHER]);
}

#[test]
fn a_multipane_with_a_guarded_member_closes_none_of_its_members() {
    let mut fixture = guarded();
    fixture.create_multipane([OTHER_PANE, GUARDED_PANE]);

    assert_error(fixture.close_by_id(OTHER_PANE));

    fixture.assert_refused(&[GUARDED_PANE, OTHER_PANE]);
    assert!(fixture.has(OTHER_PANE));
    assert!(fixture.tab().multipane_info(OTHER_PANE).is_some());

    fixture
        .screen()
        .set_pane_close_guard(GUARD, GENERATION, GUARDED, None);
    assert_success(fixture.close_by_id(OTHER_PANE));
    assert!(!fixture.has(OTHER_PANE) && !fixture.has(GUARDED_PANE));
}

#[test]
fn pane_tabs_over_a_guarded_terminal_report_the_refusal() {
    let mut fixture = guarded();
    let id = fixture.mount_tabs(GUARDED_PANE);

    let (response, result) = channels::bounded(1);
    fixture.dispatch(ScreenInstruction::PaneTabs {
        command: PaneTabsCommand::Close { id },
        client_id: CLIENT,
        response,
    });

    assert_eq!(result.recv().unwrap().unwrap_err(), REFUSAL);
    fixture.assert_refused(&[GUARDED_PANE]);
    assert!(fixture.tab().pane_tabs_info(id).is_some());

    fixture
        .screen()
        .set_pane_close_guard(GUARD, GENERATION, GUARDED, None);
    let closed = fixture
        .screen()
        .pane_tabs_command(PaneTabsCommand::Close { id }, CLIENT)
        .unwrap();
    assert!(closed.is_none());
    assert!(!fixture.has(GUARDED_PANE));
}

#[test]
fn closing_an_editor_over_a_guarded_terminal_flashes_the_visible_pane_too() {
    let mut fixture = guarded();
    let editor = PaneId::Terminal(TerminalId::new(99));
    fixture
        .tab()
        .replace_pane_with_editor_pane(editor, GUARDED_PANE)
        .unwrap();
    fixture.freed();

    assert_error(fixture.close_by_id(editor));

    fixture.assert_refused(&[GUARDED_PANE, editor]);
    assert!(fixture.has(editor));
}

#[test]
fn close_self_beside_a_guarded_terminal_takes_only_the_plugin() {
    let mut fixture = guarded();
    let (_, plugin) = open_overlay_plugin(fixture.screen(), PLUGIN, TAB, popup_coordinates());
    fixture.create_multipane([plugin, GUARDED_PANE]);

    fixture.dispatch(ScreenInstruction::CloseSelf(PLUGIN, CLIENT));

    fixture.assert_refused(&[GUARDED_PANE, plugin]);

    // The plugin thread unloads the plugin whatever the screen made of its request.
    fixture.harness.unloaded(PLUGIN, &mut HashMap::new());

    assert!(!fixture.harness.has_pane(PLUGIN));
    assert!(fixture.has(GUARDED_PANE));
    assert!(!fixture.freed().contains(&GUARDED_PANE));
    assert_error(fixture.close_by_id(GUARDED_PANE));
}

#[test]
fn dropping_an_old_instances_guards_keeps_those_of_its_replacement() {
    let mut fixture = guarded();
    fixture.screen().set_pane_close_guard(
        GUARD,
        GENERATION + 1,
        GUARDED,
        Some("Replacement".into()),
    );
    let drop = |generation| ScreenInstruction::DropPaneCloseGuards {
        plugin_id: GUARD,
        generation,
    };

    fixture.dispatch(drop(GENERATION));

    let result = answer(fixture.close_by_id(GUARDED_PANE));
    assert_eq!(
        result.error_message.as_deref(),
        Some("Replacement (plugin_20)")
    );

    fixture.dispatch(drop(GENERATION + 1));
    assert_success(fixture.close_by_id(GUARDED_PANE));
}

#[test]
fn releasing_a_launch_closes_its_guarded_slot() {
    let mut fixture = guarded();
    let gate = Arc::new(yinz_bus::agent_launch::LaunchGate::new(
        "launch".into(),
        false,
    ));
    fixture
        .screen()
        .core
        .bus
        .senders
        .launches
        .gates
        .lock()
        .unwrap()
        .insert(GUARDED, gate.clone());

    let (reply, released) = std::sync::mpsc::channel();
    fixture.dispatch(ScreenInstruction::ReleaseAgentLaunch {
        terminal_id: GUARDED,
        reply,
    });

    assert!(released.recv().unwrap());
    assert!(gate.snapshot().layout_released);
    assert!(!fixture.has(GUARDED_PANE));
    assert_eq!(fixture.errors(), []);
}

#[test]
fn a_tab_warp_drops_guards_and_still_removes_its_mounted_tooltip() {
    let mut harness = Harness::new();
    mount_compact_tooltip(&mut harness, 0, 3);
    guard(&mut harness.screen, GUARDED);

    let screen = &mut harness.screen;
    let (tab, terminals, prepared) = screen.check_tab_can_be_warped(None, CLIENT).unwrap();
    let released = release_tooltip_tab_terminals(terminals);
    screen
        .take_released_tab_for_warp(None, tab, released, prepared)
        .unwrap();

    assert!(screen.core.pane_close_guards.is_empty());
    assert!(!harness.has_pane(PLUGIN));
}

#[test]
fn a_warped_pane_loses_its_guard() {
    let mut fixture = guarded();
    let (_, released) = release_tooltip_tab_terminals(vec![GUARDED]).remove(0);

    fixture
        .screen()
        .take_released_pane_for_warp(None, GUARDED, released)
        .unwrap();

    assert!(fixture.screen().core.pane_close_guards.is_empty());
}

/// Watches the pty and background jobs of a screen from `agent_control::setup`.
fn watch(screen: &mut Screen) -> (Receiver<(PtyInstruction, ErrorContext)>, Jobs) {
    let (to_pty, pty) = channels::unbounded();
    let (to_jobs, jobs) = channels::unbounded();
    screen.core.bus.senders.to_pty = Some(SenderWithContext::new(to_pty));
    screen.core.bus.senders.to_background_jobs = Some(SenderWithContext::new(to_jobs));
    for tab in screen.core.tabs.values_mut() {
        tab.senders_mut().to_pty = screen.core.bus.senders.to_pty.clone();
    }
    (pty, jobs)
}

#[test]
fn a_refused_web_close_answers_with_the_reason_and_records_no_focus() {
    use yinz_bus::web::{WebFocusError, WebManageAction};
    let (mut screen, _messages, _writes) = setup("codex");
    report(&mut screen, hook("SessionStart"));
    let (pty, jobs) = watch(&mut screen);
    let agent = web_agents_reference(&web_agents_snapshot(&mut screen)[0]);
    let PaneId::Terminal(terminal) = PANE else {
        unreachable!()
    };
    guard(&mut screen, terminal);

    let refused = manage_web_agent(&mut screen, &agent, WebManageAction::Close);

    assert!(
        matches!(&refused, Err(WebFocusError::Unavailable(message)) if message == REFUSAL),
        "{refused:?}"
    );
    assert!(screen.core.focus_before_web_mutation.is_empty());
    assert_eq!(errors(&jobs), [(vec![PANE], REFUSAL.to_owned())]);
    assert!(screen.tab_containing_pane(PANE).is_some());
    let closes_pane = |pty: &Receiver<(PtyInstruction, ErrorContext)>| {
        pty.try_iter()
            .any(|(instruction, _)| matches!(instruction, PtyInstruction::ClosePane(PANE, _)))
    };
    assert!(!closes_pane(&pty));

    screen.set_pane_close_guard(GUARD, GENERATION, terminal, None);
    manage_web_agent(&mut screen, &agent, WebManageAction::Close).unwrap();
    assert!(closes_pane(&pty));
    assert!(screen.tab_containing_pane(PANE).is_none());
}

#[test]
fn a_refused_agent_close_reports_that_the_pane_survived() {
    let (mut screen, messages, writes) = setup("codex");
    let (_pty, jobs) = watch(&mut screen);
    report(&mut screen, hook("SessionStart"));
    screen.agent_control_with_clear(prompt(true), CLIENT, &writes);
    finish_paste(&writes);
    report(&mut screen, hook("UserPromptSubmit"));
    report(&mut screen, hook("Stop"));
    let submission = replies(&messages, CLIENT)
        .pop()
        .unwrap()
        .submission_id
        .unwrap();
    let PaneId::Terminal(terminal) = PANE else {
        unreachable!()
    };
    guard(&mut screen, terminal);

    close_completed(&mut screen, &submission);

    assert_ne!(
        replies(&messages, CLIENT).pop().unwrap().outcome,
        AgentOutcome::Ok
    );
    assert_eq!(errors(&jobs), [(vec![PANE], REFUSAL.to_owned())]);
    assert!(screen.tab_containing_pane(PANE).is_some());

    screen.set_pane_close_guard(GUARD, GENERATION, terminal, None);
    close_completed(&mut screen, &submission);
    assert_eq!(
        replies(&messages, CLIENT).pop().unwrap().outcome,
        AgentOutcome::Ok
    );
}

/// A closed agent's completed turn stays answerable. A refused close must not record one, or the
/// live agent would be answered for as closed.
#[test]
fn a_refused_close_retains_no_closed_agent() {
    for refused in [true, false] {
        let (mut screen, messages, writes) = setup("claude");
        let _watched = watch(&mut screen);
        report_kind(&mut screen, "claude", hook("SessionStart"));
        screen.agent_control_with_clear(identified_prompt("kept", true), CLIENT, &writes);
        finish_paste(&writes);
        report_kind(&mut screen, "claude", hook("UserPromptSubmit"));
        let mut stop = hook("Stop");
        stop.claude_mut().answered = Some(true).into();
        stop.claude_mut().background = Some(false).into();
        stop.message_mut().last_assistant_message = Some("DONE".into()).into();
        stop.envelope.cwd = Some("/work".into()).into();
        report_kind(&mut screen, "claude", stop);
        replies(&messages, CLIENT);
        let PaneId::Terminal(terminal) = PANE else {
            unreachable!()
        };
        if refused {
            guard(&mut screen, terminal);
        }

        let (completion, rx) = completion();
        screen
            .close_pane_from_instruction(
                PANE,
                None,
                Some(completion),
                None,
                &mut Default::default(),
            )
            .unwrap();
        if refused {
            assert_error(rx);
            // Take the pane away without any of the cleanup that samples its agent.
            screen
                .tab_containing_pane_mut(PANE)
                .unwrap()
                .close_pane(PANE, false, None);
        } else {
            assert_success(rx);
        }

        screen.agent_control_at(
            wait_submission("kept"),
            crate::screen::agent_control::Reply::Client(CLIENT),
            Instant::now() + Duration::from_millis(1),
        );
        let response = replies(&messages, CLIENT).pop().unwrap();
        assert_eq!(response.retained_submission.is_none(), refused);
    }
}

/// The corner notifications that are up.
fn notified(screen: &Screen) -> Vec<&str> {
    screen
        .notices
        .notifications
        .iter()
        .map(|notification| notification.text.as_str())
        .collect()
}

#[test]
fn a_refusal_without_a_title_to_draw_it_on_is_notified_once() {
    for mode in ["none", "tiled no-UI", "floating no-UI", "stack list"] {
        let mut fixture = guarded();
        let floating = PaneId::Terminal(TerminalId::new(3));
        let closed = if mode == "floating no-UI" {
            floating
        } else {
            GUARDED_PANE
        };
        let style = if mode == "none" {
            PaneFrameStyle::None
        } else {
            PaneFrameStyle::Titles
        };
        if mode == "stack list" {
            fixture.screen().core.stacked_pane_list.set(true);
            fixture
                .tab()
                .new_pane(
                    floating,
                    None,
                    None,
                    false,
                    true,
                    NewPanePlacement::Stacked {
                        pane_id_to_stack_under: Some(GUARDED_PANE),
                        borderless: None,
                    },
                    Some(CLIENT),
                    None,
                )
                .unwrap();
        } else if mode == "floating no-UI" {
            fixture
                .tab()
                .new_pane(
                    floating,
                    None,
                    None,
                    false,
                    true,
                    NewPanePlacement::Floating(None),
                    Some(CLIENT),
                    None,
                )
                .unwrap();
            guard(fixture.screen(), TerminalId::new(3));
        }
        let tab = fixture.tab();
        tab.set_pane_frames(style);
        tab.focus_pane_with_id(closed, false, false, CLIENT)
            .unwrap();
        if mode.ends_with("no-UI") {
            tab.toggle_active_pane_no_ui_fullscreen(CLIENT);
        }
        assert_eq!(tab.has_stack_lists(), mode == "stack list");

        for _ in 0..2 {
            fixture.dispatch(ScreenInstruction::CloseFocus {
                target: PaneTarget::Focused(CLIENT),
                completion: None,
            });
            assert_eq!(notified(fixture.screen()), [REFUSAL], "{mode}");
            assert_eq!(
                fixture.errors(),
                [(vec![closed], REFUSAL.to_owned())],
                "{mode}"
            );
        }
        assert!(fixture.has(closed), "{mode}");
    }
}

#[test]
fn a_refusal_drawn_on_a_title_is_not_notified_too() {
    for mode in ["titles", "full", "fullscreen", "floating", "multipane"] {
        let mut fixture = guarded();
        let mut closed = GUARDED_PANE;
        match mode {
            "floating" => {
                closed = PaneId::Terminal(TerminalId::new(3));
                fixture
                    .tab()
                    .new_pane(
                        closed,
                        None,
                        None,
                        false,
                        true,
                        NewPanePlacement::Floating(None),
                        Some(CLIENT),
                        None,
                    )
                    .unwrap();
                guard(fixture.screen(), TerminalId::new(3));
            },
            "multipane" => fixture.create_multipane([OTHER_PANE, GUARDED_PANE]),
            _ => {},
        }
        let tab = fixture.tab();
        // Floating panes and overlays have a frame in every style.
        tab.set_pane_frames(match mode {
            "titles" | "fullscreen" => PaneFrameStyle::Titles,
            "full" => PaneFrameStyle::Full,
            _ => PaneFrameStyle::None,
        });
        tab.focus_pane_with_id(closed, false, false, CLIENT)
            .unwrap();
        if mode == "fullscreen" {
            tab.toggle_active_pane_fullscreen(CLIENT);
        }

        fixture.dispatch(ScreenInstruction::CloseFocus {
            target: PaneTarget::Focused(CLIENT),
            completion: None,
        });

        assert_eq!(
            fixture.errors(),
            [(vec![closed], REFUSAL.to_owned())],
            "{mode}"
        );
        assert!(notified(fixture.screen()).is_empty(), "{mode}");
    }
}

#[test]
fn a_refusal_in_a_tab_nobody_views_is_notified() {
    let peer = ClientId::new(2);
    let watcher = ClientId::new(3);
    // Who still views the guarded pane's tab once `CLIENT` has left it.
    for viewer in ["nobody", "another client", "a watcher"] {
        let mut fixture = guarded();
        fixture.tab().set_pane_frames(PaneFrameStyle::Titles);
        assert!(fixture.tab().frame_title_is_visible(GUARDED_PANE));
        let screen = fixture.screen();
        if viewer == "another client" {
            screen.core.session_is_mirrored = false;
            screen.add_client(peer).unwrap();
        }
        new_tab(screen, 3, TabId::new(1));
        assert_eq!(screen.core.active_tab_ids[&CLIENT], TabId::new(1));
        if viewer == "another client" {
            assert_eq!(screen.core.active_tab_ids[&peer], TAB);
        } else if viewer == "a watcher" {
            // Watchers keep the tab of the client they followed after it detaches.
            screen.add_watcher_client(watcher).unwrap();
            screen.core.followed_client_id = Some(peer);
            screen.core.departed_followed_tab_id = Some(TAB);
            assert_eq!(screen.watched_tab_id(), Some(TAB));
        }
        fixture.errors();
        let expected: &[&str] = if viewer == "nobody" { &[REFUSAL] } else { &[] };

        // As a plugin's `CloseTerminalPane`, which cannot report the refusal itself. Trying again
        // does not stack another notification.
        for _ in 0..2 {
            assert_error(request(&mut fixture, "instruction"));
            fixture.assert_refused(&[GUARDED_PANE]);
            assert_eq!(notified(fixture.screen()), expected, "{viewer}");
        }
    }
}

const SECOND_TAB: TabId = TabId::new(1);
const THIRD: TerminalId = TerminalId::new(3);
const THIRD_PANE: PaneId = PaneId::Terminal(THIRD);

/// Every target a tab close can name.
const TAB_TARGETS: [TabTarget; 3] = [
    TabTarget::Focused(CLIENT),
    TabTarget::Id(TAB),
    TabTarget::Position(TabPosition::new(0)),
];

impl Fixture {
    /// A second tab holding terminal 3, with the client back in the first.
    fn add_second_tab(&mut self) {
        new_tab(self.screen(), 3, SECOND_TAB);
        self.screen().go_to_tab(TabNumber::new(1), CLIENT).unwrap();
        self.freed();
        self.errors();
    }

    fn withdraw(&mut self, terminal: TerminalId) {
        self.screen()
            .set_pane_close_guard(GUARD, GENERATION, terminal, None);
    }

    fn close_tab(&mut self, tab: TabTarget) -> Completion {
        let (completion, rx) = completion();
        self.dispatch(ScreenInstruction::CloseTab {
            tab,
            completion: Some(completion),
        });
        rx
    }

    fn close_group(&mut self, action: Action) -> Completion {
        let (completion, rx) = completion();
        self.dispatch(ScreenInstruction::TabGroup(
            action,
            CLIENT,
            Some(completion),
        ));
        rx
    }

    fn tabs(&self) -> Vec<TabId> {
        self.harness.screen.core.tabs.keys().copied().collect()
    }

    /// What the screen sends itself, such as the launch of the quit confirmation.
    fn watch_launches(&mut self) -> Receiver<(ScreenInstruction, ErrorContext)> {
        let (to_screen, receiver) = channels::unbounded();
        self.screen().core.bus.senders.to_screen = Some(SenderWithContext::new(to_screen));
        receiver
    }
}

fn quit_confirmations(receiver: &Receiver<(ScreenInstruction, ErrorContext)>) -> usize {
    receiver
        .try_iter()
        .filter(|(instruction, _)| {
            matches!(instruction, ScreenInstruction::LaunchPlugin(request)
                if matches!(&request.run_plugin, RunPluginOrAlias::RunPlugin(RunPlugin {
                    location: RunPluginLocation::Yinz(tag), ..
                }) if tag.as_str() == "quit-confirmation"))
        })
        .count()
}

#[test]
fn a_guard_refuses_each_tab_close_until_it_is_withdrawn() {
    for target in TAB_TARGETS {
        let mut fixture = guarded();
        fixture.add_second_tab();

        assert_error(fixture.close_tab(target));

        fixture.assert_refused(&[GUARDED_PANE]);
        assert!(fixture.has(OTHER_PANE), "{target:?}");
        assert_eq!(fixture.tabs(), [TAB, SECOND_TAB], "{target:?}");

        fixture.withdraw(GUARDED);
        assert_success(fixture.close_tab(target));

        assert_eq!(fixture.tabs(), [SECOND_TAB], "{target:?}");
        assert_eq!(fixture.errors(), [], "{target:?}");
        let mut freed = fixture.freed();
        freed.sort_unstable();
        assert_eq!(freed, [GUARDED_PANE, OTHER_PANE], "{target:?}");
    }
}

/// An error from the focused close would end the screen thread.
#[test]
fn the_screen_thread_survives_a_refused_focused_tab_close() {
    let mut mock = MockScreen::new(Size { cols: 80, rows: 24 });
    let client = mock.main_client_id;
    let screen_thread = mock.run(None, vec![]);
    let answers = Answers::new();
    let missing = PaneId::Terminal(TerminalId::new(99));
    mock.to_screen
        .send(ScreenInstruction::SetPaneCloseGuard {
            plugin_id: GUARD,
            generation: GENERATION,
            pane_id: TerminalId::new(0),
            reason: Some(REASON.into()),
        })
        .unwrap();
    mock.to_screen
        .send(ScreenInstruction::CloseTab {
            tab: TabTarget::Focused(client),
            completion: answers.completion("close tab"),
        })
        .unwrap();

    let refused = answers.wait_for(1).remove(0).1;
    assert_eq!(refused.exit_status, Some(1));
    assert_eq!(refused.error_message.as_deref(), Some(REFUSAL));

    mock.to_screen
        .send(ScreenInstruction::CloseFocus {
            target: PaneTarget::Pane(missing),
            completion: answers.completion("next"),
        })
        .unwrap();
    let next = answers.wait_for(2).remove(1).1;
    mock.teardown(vec![screen_thread]);
    assert!(
        next.error_message
            .as_deref()
            .is_some_and(|error| error.contains("not found")),
        "{next:?}"
    );
}

#[test]
fn a_hidden_guarded_terminal_refuses_the_tab_close() {
    for both in [false, true] {
        let mut fixture = guarded();
        fixture.add_second_tab();
        fixture.tab().suppress_pane(GUARDED_PANE, None);
        if both {
            // Listed before the hidden pane, but not reported before it.
            guard(fixture.screen(), OTHER);
        }

        assert_error(fixture.close_tab(TabTarget::Id(TAB)));

        fixture.assert_refused(&[GUARDED_PANE]);
        assert_eq!(notified(fixture.screen()), [REFUSAL]);
        assert_eq!(fixture.tabs(), [TAB, SECOND_TAB]);
    }
}

#[test]
fn a_group_with_one_guarded_pane_keeps_every_tab() {
    for action in [
        Action::CloseTabGroup { id: 0 },
        Action::CloseCurrentTabGroup,
    ] {
        let mut fixture = unguarded();
        fixture.add_second_tab();
        let outside = TabId::new(2);
        new_tab(fixture.screen(), 4, outside);
        fixture.screen().restore_tab_group(
            outside,
            &TiledPaneLayout {
                tab_group: Some(yinz_types::tab_bar::TabGroupInfo {
                    id: 1,
                    name: "Other".into(),
                }),
                ..Default::default()
            },
        );
        fixture
            .screen()
            .go_to_tab(TabNumber::new(1), CLIENT)
            .unwrap();
        assert_eq!(fixture.screen().group_tabs(0), [TAB, SECOND_TAB]);
        guard(fixture.screen(), THIRD);
        fixture.freed();
        fixture.errors();

        assert_error(fixture.close_group(action.clone()));

        assert_eq!(fixture.errors(), [(vec![THIRD_PANE], REFUSAL.to_owned())]);
        assert_eq!(fixture.freed(), []);
        assert_eq!(fixture.tabs(), [TAB, SECOND_TAB, outside]);

        fixture.withdraw(THIRD);
        assert_success(fixture.close_group(action));
        assert_eq!(fixture.tabs(), [outside]);
        assert_eq!(fixture.errors(), []);
    }
}

/// The reason is drawn on a title in another client's view, which the requester does not see.
#[test]
fn a_refused_group_close_is_notified_unless_the_requester_sees_the_title() {
    let peer = ClientId::new(2);
    for action in [
        Action::CloseTabGroup { id: 0 },
        Action::CloseCurrentTabGroup,
    ] {
        for requester_sees_title in [false, true] {
            let mut fixture = guarded();
            fixture.tab().set_pane_frames(PaneFrameStyle::Titles);
            assert!(fixture.tab().frame_title_is_visible(GUARDED_PANE));
            fixture.screen().core.session_is_mirrored = false;
            fixture.screen().add_client(peer).unwrap();
            fixture.add_second_tab();
            let (requester_tab, peer_tab) = if requester_sees_title {
                (TAB, SECOND_TAB)
            } else {
                (SECOND_TAB, TAB)
            };
            for (client, tab) in [(CLIENT, requester_tab), (peer, peer_tab)] {
                let number = if tab == TAB { 1 } else { 2 };
                fixture
                    .screen()
                    .go_to_tab(TabNumber::new(number), client)
                    .unwrap();
                assert_eq!(fixture.screen().core.active_tab_ids[&client], tab);
            }
            let expected: &[&str] = if requester_sees_title {
                &[]
            } else {
                &[REFUSAL]
            };

            // Trying again does not stack another notification.
            for _ in 0..2 {
                assert_error(fixture.close_group(action.clone()));
                fixture.assert_refused(&[GUARDED_PANE]);
                assert_eq!(notified(fixture.screen()), expected, "{action:?}");
            }
            assert_eq!(fixture.tabs(), [TAB, SECOND_TAB]);
        }
    }
}

#[test]
fn a_guarded_last_tab_or_group_is_refused_before_the_quit_guard_asks() {
    for target in TAB_TARGETS.map(Some).into_iter().chain([None]) {
        let mut fixture = guarded();
        let launches = fixture.watch_launches();
        fixture
            .screen()
            .set_quit_notice(PluginId::new(30), None, true);
        let close = |fixture: &mut Fixture| match target {
            Some(tab) => fixture.close_tab(tab),
            None => fixture.close_group(Action::CloseTabGroup { id: 0 }),
        };

        assert_error(close(&mut fixture));

        fixture.assert_refused(&[GUARDED_PANE]);
        assert_eq!(quit_confirmations(&launches), 0, "{target:?}");

        fixture.withdraw(GUARDED);
        let _answer = close(&mut fixture);

        assert_eq!(quit_confirmations(&launches), 1, "{target:?}");
        assert_eq!(fixture.errors(), [], "{target:?}");
        assert_eq!(fixture.tabs(), [TAB], "{target:?}");
    }
}

#[test]
fn a_tab_whose_guarded_pane_is_held_closes() {
    for target in TAB_TARGETS.map(Some).into_iter().chain([None]) {
        let mut fixture = guarded();
        fixture.add_second_tab();
        fixture
            .tab()
            .hold_pane(GUARDED_PANE, Some(0), false, RunCommand::default());

        let left: &[TabId] = match target {
            Some(tab) => {
                assert_success(fixture.close_tab(tab));
                &[SECOND_TAB]
            },
            None => {
                assert_success(fixture.close_group(Action::CloseTabGroup { id: 0 }));
                &[]
            },
        };

        assert_eq!(fixture.tabs(), left, "{target:?}");
        assert_eq!(fixture.errors(), [], "{target:?}");
        assert!(fixture.screen().core.pane_close_guards.is_empty());
    }
}

#[test]
fn a_tab_that_is_still_loading_closes_despite_a_guard() {
    for target in [
        TabTarget::Id(SECOND_TAB),
        TabTarget::Position(TabPosition::new(1)),
    ] {
        let mut fixture = unguarded();
        fixture
            .screen()
            .new_tab(SECOND_TAB, (vec![], vec![]), None, None)
            .unwrap();
        add_pane_to_tab(fixture.screen(), SECOND_TAB, THIRD_PANE, false);
        guard(fixture.screen(), THIRD);
        assert!(fixture.screen().core.tabs[&SECOND_TAB].is_pending());
        assert!(!fixture.screen().core.pane_close_guards.is_empty());

        assert_success(fixture.close_tab(target));

        assert_eq!(fixture.tabs(), [TAB], "{target:?}");
        assert_eq!(fixture.errors(), [], "{target:?}");
    }
}

#[test]
fn warping_out_a_tab_ignores_and_drops_its_guards() {
    let mut fixture = guarded();
    fixture.add_second_tab();

    let screen = fixture.screen();
    let (tab, terminals, prepared) = screen.check_tab_can_be_warped(Some(TAB), CLIENT).unwrap();
    let released = release_tooltip_tab_terminals(terminals);
    screen
        .take_released_tab_for_warp(None, tab, released, prepared)
        .unwrap();

    assert!(screen.core.pane_close_guards.is_empty());
    assert_eq!(fixture.tabs(), [SECOND_TAB]);
    assert_eq!(fixture.errors(), []);
}

#[test]
fn quitting_ignores_pane_guards() {
    let mut fixture = guarded();
    let launches = fixture.watch_launches();

    fixture.dispatch(ScreenInstruction::ConfirmQuit(CLIENT, None));

    assert_eq!(quit_confirmations(&launches), 1);
    assert_eq!(fixture.errors(), []);
    assert!(notified(fixture.screen()).is_empty());
}
