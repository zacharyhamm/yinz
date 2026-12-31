//! Slash commands and conversation resets that a plugin provider declares.
use super::*;
use yinz_bus::command_palette::AgentAction;
use yinz_types::agent::provider::{with_snapshot, AgentInput, AgentProvider};

const KIND: &str = "reset-agent";
const NEXT: &str = "next-conversation";

fn declared(slash_commands: bool, reset_command: Option<&str>) -> Vec<AgentProvider> {
    let provider = AgentProvider {
        kind: KIND.into(),
        executable: KIND.into(),
        input: Some(AgentInput {
            paste_prefix: "Task: ".into(),
            newline: "\r".into(),
            clear_key: "Ctrl u".into(),
            submit_key: "Ctrl j".into(),
            slash_commands,
            reset_command: reset_command.map(Into::into),
            ..Default::default()
        }),
        ..Default::default()
    };
    provider.validate().unwrap();
    vec![provider]
}

fn in_conversation(hook: AgentHook, conversation: &str) -> AgentHook {
    with_fields(&hook, json!({ "session_id": conversation }))
}

fn submit(text: &str, conversation: &str) -> AgentHook {
    let text = format!("Task: {text}");
    in_conversation(submit_hook(&text, "prompt"), conversation)
}

struct Fixture {
    screen: Screen,
    messages: CapturedClientMessages,
    writes: Receiver<(PtyWriteInstruction, ErrorContext)>,
    now: Instant,
}

impl Fixture {
    fn new() -> Self {
        let (mut screen, messages, writes) = setup(KIND);
        report_kind(&mut screen, KIND, hook("SessionStart"));
        Self {
            screen,
            messages,
            writes,
            now: Instant::now(),
        }
    }

    fn send(&mut self, request: AgentRequest) {
        let client = crate::screen::agent_control::Reply::Client(CLIENT);
        self.screen.agent_control_at(request, client, self.now);
    }

    /// Advance the controller's clock, acknowledging every write at once.
    fn advance(&mut self, millis: u64) -> Vec<u8> {
        let mut written = finish_paste(&self.writes);
        for _ in 0..millis / 50 {
            self.now += Duration::from_millis(50);
            self.screen.refresh_agent_controls_at(self.now);
            written.extend(finish_paste(&self.writes));
        }
        written
    }

    fn report(&mut self, hook: AgentHook) {
        report_kind(&mut self.screen, KIND, hook);
    }

    fn start(&mut self, conversation: &str) {
        self.report(in_conversation(hook("SessionStart"), conversation));
    }

    fn reply(&self) -> Option<AgentResponse> {
        let mut replies = replies(&self.messages, CLIENT);
        assert!(replies.len() < 2, "{replies:?}");
        replies.pop()
    }

    fn outcome(&self) -> Option<AgentOutcome> {
        self.reply().map(|reply| reply.outcome)
    }

    /// Reset from the CLI or the web, without a report from the agent.
    fn reset(&mut self, web: bool) {
        self.send(if web {
            web_prompt(KIND, "reset", "/new")
        } else {
            timed_prompt("reset", "/new", 30_000)
        });
        assert!(self.advance(3_000).ends_with(b"/new\n"));
        let reply = self.reply().unwrap();
        assert_eq!(reply.outcome, AgentOutcome::CommandSent);
        assert!(!reply.acknowledged);
        assert_eq!(reply.submission_id.as_deref(), Some("reset"));
        assert!(reply.message.unwrap().contains("not verified"));
    }

    fn conversation(&self) -> Option<String> {
        self.screen.agent_status_for_test().agent.session_id
    }
}

#[test]
fn web_slash_command_types_the_name_and_pastes_arguments_with_the_declared_newline() {
    with_snapshot(&declared(true, None), || {
        let mut fixture = Fixture::new();
        fixture.send(web_prompt(KIND, "command", "/review the diff\nand tests"));
        let written = fixture.advance(1_000);
        assert!(
            written.ends_with(b"/review\x1b[200~ the diff\rand tests\x1b[201~\n"),
            "{:?}",
            String::from_utf8_lossy(&written)
        );
        assert!(!written.windows(5).any(|bytes| bytes == b"Task:"));
        let reply = fixture.reply().unwrap();
        assert_eq!(reply.outcome, AgentOutcome::CommandSent);
        assert_eq!(reply.submission_id.as_deref(), Some("command"));
    });
}

#[test]
fn undeclared_slash_commands_and_resets_are_refused_without_input() {
    for (slash, reset, web, text) in [
        (false, None, true, "/review diff"),
        (false, Some("/new"), true, "/new"),
        (false, None, false, "/new"),
        (true, None, false, "/new"),
        (true, Some("/new"), false, "/new please"),
        (true, Some("/new"), false, " /new"),
        (true, Some("/new"), false, "/review diff"),
    ] {
        with_snapshot(&declared(slash, reset), || {
            let mut fixture = Fixture::new();
            fixture.send(if web {
                web_prompt(KIND, "one", text)
            } else {
                timed_prompt("one", text, 30_000)
            });
            let reply = fixture.reply().unwrap();
            assert_eq!(reply.outcome, AgentOutcome::Rejected, "{text:?} web={web}");
            let expected = if web { "unsupported" } else { "send-keys" };
            assert!(reply.message.unwrap().contains(expected), "{text:?}");
            assert!(fixture.advance(1_000).is_empty());
        });
    }
}

#[test]
fn cli_reset_reports_the_new_conversation_and_restores_readiness() {
    with_snapshot(&declared(false, Some("/new")), || {
        for ends_first in [false, true] {
            let mut fixture = Fixture::new();
            fixture.send(timed_prompt("reset", "/new", 30_000));
            let written = fixture.advance(1_000);
            assert!(written.ends_with(b"/new\n"), "{written:?}");
            assert!(!written.windows(5).any(|bytes| bytes == b"Task:"));
            assert_eq!(fixture.outcome(), None);
            if ends_first {
                fixture.report(hook("SessionEnd"));
                assert_eq!(fixture.outcome(), Some(AgentOutcome::TargetChanged));
            }
            fixture.start(NEXT);
            if !ends_first {
                assert_eq!(fixture.outcome(), Some(AgentOutcome::TargetChanged));
            }
            assert_eq!(fixture.conversation().as_deref(), Some(NEXT));
            assert!(fixture.screen.agent_status_for_test().ready, "{ends_first}");
            let mut next = timed_prompt("next", "work", 30_000);
            if let AgentRequest::Prompt {
                expected_session_id,
                ..
            } = &mut next
            {
                *expected_session_id = Some(NEXT.into());
            }
            fixture.send(next);
            assert!(fixture
                .advance(1_000)
                .ends_with(b"Task: \x1b[200~work\x1b[201~\n"));
            fixture.report(submit("work", NEXT));
            fixture.report(in_conversation(hook("Stop"), NEXT));
            assert_eq!(fixture.outcome(), Some(AgentOutcome::Completed));
        }
    });
}

#[test]
fn cli_reset_without_a_report_settles_after_a_bounded_wait() {
    with_snapshot(&declared(false, Some("/new")), || {
        for (timeout, typed, settles_within) in [
            (30_000, false, 2_000),
            (30_000, true, 2_000),
            (1_000, false, 1_000),
        ] {
            let mut fixture = Fixture::new();
            fixture.send(timed_prompt("reset", "/new", timeout));
            assert!(fixture.advance(700).ends_with(b"/new\n"));
            assert_eq!(fixture.outcome(), None, "{timeout}");
            if typed {
                // The command already left the editor, so later input cannot interrupt it.
                fixture.screen.agent_write_for_test();
            }
            fixture.advance(settles_within);
            assert_eq!(fixture.outcome(), Some(AgentOutcome::CommandSent));
            fixture.send(wait_submission("reset"));
            fixture.advance(50);
            assert_eq!(fixture.outcome(), Some(AgentOutcome::CommandSent));
            // Nothing keeps later prompts out, even if the agent stays in its conversation.
            fixture.send(timed_prompt("next", "work", 30_000));
            fixture.advance(1_000);
            fixture.report(submit("work", "conversation"));
            fixture.report(hook("Stop"));
            assert_eq!(fixture.outcome(), Some(AgentOutcome::Completed));
        }
    });
}

#[test]
fn a_reset_abandoned_before_its_receipt_is_released_by_it() {
    with_snapshot(&declared(false, Some("/new")), || {
        for disconnected in [false, true] {
            let mut fixture = Fixture::new();
            fixture.send(timed_prompt("reset", "/new", 1_000));
            // Hold back the receipt of the submit key only.
            let mut receipt = None;
            for _ in 0..19 {
                fixture.now += Duration::from_millis(50);
                fixture.screen.refresh_agent_controls_at(fixture.now);
                for (instruction, _) in fixture.writes.try_iter() {
                    if let PtyWriteInstruction::Write(bytes, _, completion) = instruction
                        && bytes == b"\n"
                    {
                        receipt = completion;
                    }
                }
            }
            let receipt = receipt.expect("the submit key requests a receipt");
            if disconnected {
                fixture
                    .screen
                    .agents
                    .detach_agent_controls(&fixture.screen.core, CLIENT);
            } else {
                fixture.advance(100);
                assert_eq!(fixture.outcome(), Some(AgentOutcome::TimedOut));
            }
            drop(receipt);
            fixture.advance(50);
            replies(&fixture.messages, CLIENT);
            fixture.send(timed_prompt("next", "work", 30_000));
            fixture.advance(1_000);
            fixture.report(submit("work", NEXT));
            fixture.report(in_conversation(hook("Stop"), NEXT));
            assert_eq!(fixture.outcome(), Some(AgentOutcome::Completed));
        }
    });
}

#[test]
fn the_prompt_after_a_reset_binds_to_the_conversation_it_starts() {
    with_snapshot(&declared(true, Some("/new")), || {
        for web in [false, true] {
            for order in ["submit", "start", "end", "early", "early_end", "typed_end"] {
                let mut fixture = Fixture::new();
                fixture.reset(web);
                fixture.send(timed_prompt("next", "work", 30_000));
                match order {
                    // The reset's own late report arrives while the composer is cleared.
                    "early" => {
                        fixture.advance(100);
                        fixture.start(NEXT);
                    },
                    "early_end" => {
                        fixture.advance(100);
                        fixture.report(hook("SessionEnd"));
                        fixture.advance(500);
                        fixture.start(NEXT);
                    },
                    // The text is in the composer, but the submit key is not sent yet.
                    "typed_end" => {
                        let mut written = Vec::new();
                        while !written.ends_with(b"work\x1b[201~") {
                            written.extend(fixture.advance(50));
                        }
                        fixture.report(hook("SessionEnd"));
                        assert!(fixture.advance(500).is_empty());
                        fixture.start(NEXT);
                    },
                    _ => {},
                }
                assert!(fixture.advance(1_500).ends_with(b"\n"), "{web} {order}");
                assert_eq!(fixture.outcome(), None, "{web} {order}");
                match order {
                    "start" => fixture.start(NEXT),
                    "end" => {
                        fixture.report(hook("SessionEnd"));
                        fixture.advance(100);
                        fixture.start(NEXT);
                    },
                    _ => {},
                }
                fixture.advance(100);
                assert_eq!(fixture.outcome(), None, "a start acknowledges nothing");
                fixture.report(submit("work", NEXT));
                assert_eq!(fixture.outcome(), None);
                fixture.report(in_conversation(hook("Stop"), NEXT));
                let reply = fixture.reply().unwrap();
                assert_eq!(reply.outcome, AgentOutcome::Completed, "{web} {order}");
                assert!(reply.acknowledged);
                assert_eq!(reply.submission_id.as_deref(), Some("next"));
                assert_eq!(reply.agents[0].agent.session_id.as_deref(), Some(NEXT));
            }
        }
    });
}

#[test]
fn a_reset_leaves_every_other_conversation_guard_in_place() {
    with_snapshot(&declared(true, Some("/new")), || {
        for case in [
            "no_reset",
            "foreign_submit",
            "resumed",
            "tool",
            "second_change",
            "continued",
            "ended",
        ] {
            let mut fixture = Fixture::new();
            if case != "no_reset" {
                fixture.reset(false);
            }
            if case == "continued" {
                // A turn in the old conversation shows that the reset did not replace it.
                fixture.report(submit("typed by hand", "conversation"));
                fixture.report(hook("Stop"));
            }
            fixture.send(timed_prompt("next", "work", 30_000));
            assert!(fixture.advance(1_500).ends_with(b"\n"), "{case}");
            match case {
                "foreign_submit" => fixture.report(submit("something else", NEXT)),
                "resumed" => fixture.report(with_fields(
                    &hook("SessionStart"),
                    json!({ "session_id": NEXT, "source": "resume" }),
                )),
                "tool" => fixture.report(in_conversation(hook("PreToolUse"), NEXT)),
                "second_change" => {
                    fixture.start(NEXT);
                    assert_eq!(fixture.outcome(), None);
                    fixture.start("third-conversation");
                },
                "ended" => {
                    fixture.report(hook("SessionEnd"));
                    fixture.advance(1_000);
                    assert_eq!(fixture.outcome(), None);
                    fixture.advance(30_000);
                },
                _ => fixture.start(NEXT),
            }
            fixture.advance(50);
            assert_eq!(
                fixture.outcome(),
                Some(AgentOutcome::TargetChanged),
                "{case}"
            );
        }
    });
}

#[test]
fn a_wait_for_the_prompt_after_a_reset_follows_it() {
    with_snapshot(&declared(true, Some("/new")), || {
        let mut fixture = Fixture::new();
        fixture.reset(true);
        fixture.send(timed_prompt("next", "work", 1_000));
        fixture.advance(1_100);
        assert_eq!(fixture.outcome(), Some(AgentOutcome::TimedOut));
        fixture.send(wait_submission("next"));
        fixture.start(NEXT);
        fixture.report(submit("work", NEXT));
        assert_eq!(fixture.outcome(), None);
        fixture.report(in_conversation(hook("Stop"), NEXT));
        fixture.advance(50);
        let reply = fixture.reply().unwrap();
        assert_eq!(reply.outcome, AgentOutcome::Completed);
        assert!(reply.acknowledged);
    });
}

#[test]
fn a_later_wait_for_the_prompt_after_a_reset_needs_the_new_conversation() {
    with_snapshot(&declared(false, Some("/new")), || {
        let mut fixture = Fixture::new();
        fixture.reset(false);
        fixture.send(timed_prompt("next", "work", 1_000));
        fixture.advance(1_100);
        assert_eq!(fixture.outcome(), Some(AgentOutcome::TimedOut));
        fixture.start(NEXT);
        fixture.report(submit("work", NEXT));
        // The old ID is refused, and the refusal names the conversation to wait with.
        fixture.send(wait_submission("next"));
        let reply = fixture.reply().unwrap();
        assert_eq!(reply.outcome, AgentOutcome::TargetChanged);
        assert_eq!(reply.submission_id.as_deref(), Some("next"));
        let current = reply.agents[0].agent.session_id.clone();
        assert_eq!(current.as_deref(), Some(NEXT));
        let mut wait = wait_submission("next");
        if let AgentRequest::WaitTurn {
            expected_session_id,
            ..
        } = &mut wait
        {
            *expected_session_id = current;
        }
        fixture.send(wait);
        fixture.advance(50);
        assert_eq!(fixture.outcome(), None);
        fixture.report(in_conversation(hook("Stop"), NEXT));
        fixture.advance(50);
        let reply = fixture.reply().unwrap();
        assert_eq!(reply.outcome, AgentOutcome::Completed);
        assert!(reply.acknowledged);
    });
}

#[test]
fn nothing_queues_behind_a_declared_reset() {
    // A name other than the common ones shows that the declaration decides.
    with_snapshot(&declared(true, Some("/fresh")), || {
        for web in [false, true] {
            let mut fixture = Fixture::new();
            fixture.send(if web {
                web_prompt(KIND, "reset", "/fresh")
            } else {
                timed_prompt("reset", "/fresh", 30_000)
            });
            for step in [0, 400] {
                fixture.advance(step);
                let other = ClientId::new(2);
                fixture
                    .screen
                    .agent_control(timed_prompt("after", "work", 30_000), other);
                let refused = replies(&fixture.messages, other).pop().unwrap();
                assert_eq!(refused.outcome, AgentOutcome::Rejected, "{web} {step}");
            }
            fixture.advance(3_000);
            assert_eq!(fixture.outcome(), Some(AgentOutcome::CommandSent));
        }
    });
}

#[test]
fn the_prompt_after_a_reset_ends_at_once_when_the_agent_exits() {
    with_snapshot(&declared(true, Some("/new")), || {
        for delivered in [false, true] {
            let mut fixture = Fixture::new();
            fixture.reset(false);
            fixture.send(timed_prompt("next", "work", 30_000));
            let written = fixture.advance(if delivered { 1_500 } else { 100 });
            assert_eq!(written.ends_with(b"\n"), delivered);
            fixture.report(hook("SessionEnd"));
            fixture.advance(100);
            assert_eq!(
                fixture.outcome(),
                None,
                "a new conversation may still start"
            );
            // The pane runs a shell now.
            fixture
                .screen
                .core
                .tabs
                .get_mut(&TabId::new(0))
                .unwrap()
                .get_pane_with_id_mut(PANE)
                .unwrap()
                .terminal_mut()
                .unwrap()
                .set_launch_command(RunCommand::new(PathBuf::from("bash")), Default::default());
            assert!(fixture.advance(50).is_empty(), "{delivered}");
            let reply = fixture.reply().expect("an answer before the deadline");
            assert_eq!(reply.outcome, AgentOutcome::TargetChanged, "{delivered}");
            assert_eq!(reply.submission_id.as_deref(), Some("next"));
            assert!(fixture.advance(1_000).is_empty(), "{delivered}");
        }
    });
}

#[test]
fn a_background_report_cancels_a_reset_that_is_being_prepared() {
    with_snapshot(&declared(true, Some("/new")), || {
        for web in [false, true] {
            for state in ["running", "ended"] {
                let mut fixture = Fixture::new();
                fixture.send(if web {
                    web_prompt(KIND, "reset", "/new")
                } else {
                    timed_prompt("reset", "/new", 30_000)
                });
                fixture.advance(100);
                assert_eq!(fixture.outcome(), None);
                fixture.report(with_fields(
                    &hook("BackgroundWork"),
                    json!({ "background_work": { "state": state } }),
                ));
                let written = fixture.advance(3_000);
                assert!(!written.windows(4).any(|bytes| bytes == b"/new"));
                assert_eq!(
                    fixture.outcome(),
                    Some(AgentOutcome::Interrupted),
                    "{web} {state}"
                );
            }
        }
    });
}

/// Open the palette's agent view, send `/new` and return the prompt action it requests.
fn palette_reset(
    screen: &mut Screen,
    requests: &Receiver<(PluginInstruction, ErrorContext)>,
) -> yinz_bus::command_palette::AgentRequest {
    let key = |screen: &mut Screen, key| {
        let key = Some(KeyWithModifier::new(key));
        assert!(screen.command_palette_handles_input(&key, &[], false, CLIENT));
    };
    screen.toggle_command_palette(CLIENT);
    let query = format!("provider:{KIND}");
    assert!(screen.command_palette_handles_input(&None, query.as_bytes(), false, CLIENT));
    key(screen, BareKey::Enter);
    key(screen, BareKey::Char('p'));
    assert!(screen.command_palette_handles_input(&None, b"/new", false, CLIENT));
    key(screen, BareKey::Enter);
    requests
        .try_iter()
        .find_map(|(instruction, _)| match instruction {
            PluginInstruction::PaletteAgent(request)
                if matches!(request.action, AgentAction::Prompt { .. }) =>
            {
                Some(*request)
            },
            _ => None,
        })
        .expect("the palette sends the prompt")
}

#[test]
fn the_palette_shows_a_reported_reset_as_sent_only_if_it_was_delivered() {
    use yinz_bus::command_palette::{AgentReply, Instruction};
    with_snapshot(&declared(false, Some("/new")), || {
        for (report, stage, delivered) in [
            ("SessionStart", "settling", true),
            ("SessionEnd", "settling", true),
            // The report arrives before any pass has read the submit key's receipt.
            ("SessionStart", "receipt", true),
            ("SessionEnd", "receipt", true),
            ("SessionStart", "failed", false),
            // The command is in the composer, but the submit key is not sent.
            ("SessionStart", "typed", false),
            ("SessionEnd", "typed", false),
            ("SessionStart", "preparing", false),
        ] {
            let case = format!("{report} {stage}");
            let mut fixture = Fixture::new();
            let (to_plugin, requests) = channels::unbounded();
            fixture.screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(to_plugin));
            let request = palette_reset(&mut fixture.screen, &requests);
            let AgentAction::Prompt {
                pane_id,
                session_id,
                submission_id,
                ..
            } = &request.action
            else {
                unreachable!()
            };
            // The request that the plugin thread makes of the controller.
            fixture.send(AgentRequest::Prompt {
                pane_id: *pane_id,
                expected_session_id: session_id.clone(),
                submission_id: Some(submission_id.clone()),
                preserve_draft: false,
                prompt: request.values[0].clone(),
                wait: false,
                timeout_ms: 30_000,
                accept_steered: true,
            });
            let mut written = Vec::new();
            let reached: &[u8] = match stage {
                "settling" => b"/new\n",
                "preparing" => b"",
                _ => b"/new",
            };
            for _ in 0..40 {
                if written.ends_with(reached) {
                    break;
                }
                written.extend(fixture.advance(50));
            }
            assert!(written.ends_with(reached), "{case}: {written:?}");
            match stage {
                // Read the receipt that the last step completed.
                "settling" => assert!(fixture.advance(50).is_empty(), "{case}"),
                "receipt" | "failed" => {
                    let mut completion = (0..40)
                        .find_map(|_| {
                            fixture.now += Duration::from_millis(50);
                            fixture.screen.refresh_agent_controls_at(fixture.now);
                            fixture
                                .writes
                                .try_iter()
                                .find_map(|(write, _)| match write {
                                    PtyWriteInstruction::Write(bytes, _, completion)
                                        if bytes == b"\n" =>
                                    {
                                        completion
                                    },
                                    _ => None,
                                })
                        })
                        .expect("the submit key requests a receipt");
                    if stage == "failed" {
                        completion.set_error_message("write failed".into());
                    }
                    drop(completion);
                },
                _ => {},
            }
            assert_eq!(fixture.outcome(), None, "{case}");
            if report == "SessionStart" {
                fixture.start(NEXT);
            } else {
                fixture.report(hook(report));
            }
            fixture.advance(50);
            let reply = fixture.reply().expect("the report ends the wait");
            let expected = if stage == "failed" {
                AgentOutcome::Failed
            } else {
                AgentOutcome::TargetChanged
            };
            assert_eq!(reply.outcome, expected, "{case}");

            let (to_screen, actions) = channels::unbounded();
            fixture.screen.core.bus.senders.to_screen = Some(SenderWithContext::new(to_screen));
            fixture
                .screen
                .plugin_palette_instruction(Instruction::AgentReply {
                    client: CLIENT,
                    opening: request.opening,
                    step: request.step,
                    reply: Ok(AgentReply::Prompted(reply)),
                });
            let notices: Vec<_> = actions
                .try_iter()
                .filter_map(|(instruction, _)| match instruction {
                    ScreenInstruction::Notify(message, ..) => Some(message),
                    _ => None,
                })
                .collect();
            let text = fixture.screen.palette.command_palettes[&CLIENT]
                .widget()
                .agent_prompt_text();
            let server = screen_wired_to_server(&mut fixture.screen);
            let mut grid = grid_for_render_snapshot(Size { cols: 80, rows: 24 });
            let frame = render_frame_into(&mut fixture.screen, &server, CLIENT, &mut grid);
            if delivered {
                assert_eq!(
                    notices,
                    ["Reset command sent. The old conversation is no longer open in this pane."],
                    "{case}"
                );
                assert_eq!(text.unwrap_or_default(), "", "{case}");
                assert!(!frame.contains("TargetChanged"), "{case}: {frame}");
            } else {
                assert!(notices.is_empty(), "{case}: {notices:?}");
                assert_eq!(text.as_deref(), Some("/new"), "{case}");
                assert!(!frame.contains("Reset command sent"), "{case}: {frame}");
            }
        }
    });
}
