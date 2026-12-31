//! Prompts for busy agents of plugin providers, which declare what text does during a turn.
use super::*;
use yinz_types::agent::provider::{
    register, unregister_owner, AgentInput, AgentProvider, MidTurnInput,
};

const KIND: &str = "mid-turn-agent";
const OWNER: u64 = 70_401;
const EARLIER: ClientId = ClientId::new(2);
const CLEAR: &[u8] = &[0x15];
const MODES: [MidTurnInput; 2] = [MidTurnInput::Joins, MidTurnInput::Queued];

fn declare(mid_turn: Option<MidTurnInput>, clear_key_mid_turn: bool) -> AgentProvider {
    AgentProvider {
        kind: KIND.into(),
        executable: KIND.into(),
        input: Some(AgentInput {
            clear_key: "Ctrl u".into(),
            submit_delay_ms: 200,
            mid_turn,
            clear_key_mid_turn,
            ..Default::default()
        }),
        ..Default::default()
    }
}

type Start = fn(AgentProvider) -> Agent;

struct Agent {
    screen: Screen,
    messages: CapturedClientMessages,
    writes: Receiver<(PtyWriteInstruction, ErrorContext)>,
}

impl Drop for Agent {
    fn drop(&mut self) {
        unregister_owner(OWNER);
    }
}

impl Agent {
    fn idle(provider: AgentProvider) -> Self {
        register(OWNER, provider).unwrap();
        let (screen, messages, writes) = setup(KIND);
        let mut agent = Self {
            screen,
            messages,
            writes,
        };
        agent.report("SessionStart", "none");
        agent
    }

    /// Busy with a turn that an earlier Yinz prompt started and still observes.
    fn working(provider: AgentProvider) -> Self {
        let mut agent = Self::idle(provider);
        agent.start_earlier();
        agent
    }

    fn start_earlier(&mut self) {
        let written = self.send(EARLIER, text_prompt("earlier", "first", true));
        assert!(written.ends_with(&pasted("first")), "{written:?}");
        self.submitted("first", "one");
        assert_eq!(pane_state(&self.screen), AgentState::Busy);
        assert!(self.replies(EARLIER).is_empty());
    }

    /// Busy with a turn a person started by typing, so consumption is unknown.
    fn typed_turn(provider: AgentProvider) -> Self {
        let mut agent = Self::idle(provider);
        agent.type_key();
        agent.submitted("typed", "one");
        agent
    }

    fn type_key(&mut self) {
        self.screen.agent_write_for_test();
        finish_paste(&self.writes);
    }

    fn report(&mut self, name: &str, turn: &str) {
        report_kind(
            &mut self.screen,
            KIND,
            with_fields(&hook(name), json!({"turn_id": turn})),
        );
    }

    fn submitted(&mut self, text: &str, turn: &str) {
        report_kind(
            &mut self.screen,
            KIND,
            with_fields(
                &hook("UserPromptSubmit"),
                json!({"turn_id": turn, "prompt": text}),
            ),
        );
    }

    /// Send a prompt and leave its first write unfinished.
    fn begin(&mut self, client: ClientId, request: AgentRequest, now: Instant) {
        self.screen.agent_control_at(
            request,
            crate::screen::agent_control::Reply::Client(client),
            now,
        );
    }

    fn advance(&mut self, now: Instant) -> Vec<u8> {
        let mut written = finish_paste(&self.writes);
        for step in 1..=20 {
            self.screen
                .refresh_agent_controls_at(now + Duration::from_millis(step * 100));
            written.extend(finish_paste(&self.writes));
        }
        written
    }

    /// Send a prompt and return every byte written until it was submitted or refused.
    fn send(&mut self, client: ClientId, request: AgentRequest) -> Vec<u8> {
        let now = Instant::now();
        self.begin(client, request, now);
        self.advance(now)
    }

    fn replies(&self, client: ClientId) -> Vec<AgentResponse> {
        replies(&self.messages, client)
    }

    fn reply(&self, client: ClientId) -> AgentResponse {
        let mut replies = self.replies(client);
        assert_eq!(replies.len(), 1, "{replies:?}");
        replies.remove(0)
    }

    fn refused(&mut self, reason: NotReadyReason, why: &str) -> AgentResponse {
        let refused = self.refused_for(CLIENT, reason, why);
        assert!(self.replies(EARLIER).is_empty(), "{why}");
        refused
    }

    fn refused_for(
        &mut self,
        client: ClientId,
        reason: NotReadyReason,
        why: &str,
    ) -> AgentResponse {
        let written = self.send(client, text_prompt("refused", "next", true));
        assert!(written.is_empty(), "{why}: {written:?}");
        let refused = self.reply(client);
        assert_eq!(refused.outcome, AgentOutcome::Rejected, "{why}");
        assert_eq!(refused.agents[0].not_ready_reason, Some(reason), "{why}");
        refused
    }
}

fn pasted(text: &str) -> Vec<u8> {
    format!("\x1b[200~{text}\x1b[201~\r").into_bytes()
}

fn completed(response: &AgentResponse, turn: &str) {
    assert_eq!(response.outcome, AgentOutcome::Completed, "{response:?}");
    assert!(response.acknowledged);
    assert_eq!(response.turn_id.as_deref(), Some(turn));
}

#[test]
fn a_joined_prompt_ends_with_the_running_turn() {
    for wait in [false, true] {
        let mut agent = Agent::working(declare(Some(MidTurnInput::Joins), false));
        assert!(agent.screen.agent_status_for_test().ready);
        let written = agent.send(CLIENT, text_prompt("next", "second", wait));
        assert_eq!(written, pasted("second"), "no marker and no clear key");
        assert!(agent.replies(CLIENT).is_empty());
        agent.submitted("second", "one");
        if !wait {
            let accepted = agent.reply(CLIENT);
            assert_eq!(accepted.outcome, AgentOutcome::Submitted);
            assert_eq!(accepted.turn_id.as_deref(), Some("one"));
        }
        assert!(agent.replies(CLIENT).is_empty());
        assert!(agent.replies(EARLIER).is_empty());
        agent.report("Stop", "one");
        completed(&agent.reply(EARLIER), "one");
        if !wait {
            agent.screen.agent_control(wait_submission("next"), CLIENT);
        }
        completed(&agent.reply(CLIENT), "one");
    }
}

#[test]
fn a_joined_prompt_the_turn_missed_follows_the_turn_that_reports_it() {
    let mut agent = Agent::working(declare(Some(MidTurnInput::Joins), false));
    agent.send(CLIENT, text_prompt("next", "second", true));
    agent.report("Stop", "one");
    completed(&agent.reply(EARLIER), "one");
    assert!(agent.replies(CLIENT).is_empty());
    agent.submitted("second", "two");
    agent.report("Stop", "two");
    completed(&agent.reply(CLIENT), "two");
}

#[test]
fn a_queued_prompt_belongs_to_the_turn_that_takes_it_up() {
    for wait in [false, true] {
        let mut agent = Agent::working(declare(Some(MidTurnInput::Queued), false));
        let written = agent.send(CLIENT, text_prompt("next", "second", wait));
        assert_eq!(written, pasted("second"), "no marker and no clear key");
        // Reported while it is only queued, under the turn that was already running.
        agent.submitted("second", "one");
        assert!(agent.replies(CLIENT).is_empty());
        assert!(agent.replies(EARLIER).is_empty());
        agent.report("Stop", "one");
        completed(&agent.reply(EARLIER), "one");
        // The agent reports idle before it takes the prompt up.
        assert_eq!(pane_state(&agent.screen), AgentState::Idle);
        assert!(agent.replies(CLIENT).is_empty());
        agent.submitted("second", "two");
        if !wait {
            let accepted = agent.reply(CLIENT);
            assert_eq!(accepted.outcome, AgentOutcome::Submitted);
            assert_eq!(accepted.turn_id.as_deref(), Some("two"));
            agent.screen.agent_control(wait_submission("next"), CLIENT);
        }
        assert!(agent.replies(CLIENT).is_empty());
        agent.report("Stop", "two");
        completed(&agent.reply(CLIENT), "two");
    }
}

#[test]
fn a_queued_prompt_taken_up_before_the_turn_is_seen_to_end_leaves_the_earlier_one() {
    let mut agent = Agent::working(declare(Some(MidTurnInput::Queued), false));
    agent.send(CLIENT, text_prompt("next", "second", true));
    agent.submitted("second", "two");
    assert!(agent.replies(EARLIER).is_empty());
    agent.report("Stop", "one");
    completed(&agent.reply(EARLIER), "one");
    assert!(agent.replies(CLIENT).is_empty());
    agent.report("Stop", "two");
    completed(&agent.reply(CLIENT), "two");
}

#[test]
fn identical_queued_prompts_each_get_their_own_turn() {
    let mut agent = Agent::working(declare(Some(MidTurnInput::Queued), false));
    let third = ClientId::new(3);
    for (client, id) in [(CLIENT, "next"), (third, "last")] {
        let written = agent.send(client, text_prompt(id, "same", true));
        assert_eq!(written, pasted("same"), "queued text is not a draft");
    }
    agent.report("Stop", "one");
    completed(&agent.reply(EARLIER), "one");
    for (client, turn) in [(CLIENT, "two"), (third, "three")] {
        // The second copy is a repeated report of the same turn.
        agent.submitted("same", turn);
        agent.submitted("same", turn);
        agent.report("Stop", turn);
        completed(&agent.reply(client), turn);
    }
}

#[test]
fn a_provider_without_the_declaration_must_be_idle() {
    let mut agent = Agent::working(declare(None, false));
    agent.refused(NotReadyReason::NotIdle, "undeclared");
    agent.report("Stop", "one");
    completed(&agent.reply(EARLIER), "one");
}

#[test]
fn a_possible_draft_is_refused_unless_the_clear_key_is_safe() {
    for mode in MODES {
        let start: [(&str, Start); 2] = [
            ("a person's turn", Agent::typed_turn),
            ("a draft beside a Yinz prompt", |provider| {
                let mut agent = Agent::working(provider);
                agent.type_key();
                // The typed key ends the earlier observation by design.
                agent.screen.refresh_agent_controls();
                agent.replies(EARLIER);
                agent
            }),
        ];
        for (why, start) in start {
            let mut agent = start(declare(Some(mode), false));
            assert_eq!(
                agent.screen.agent_status_for_test().not_ready_reason,
                Some(NotReadyReason::UnconsumedInput)
            );
            let refused = agent.refused(NotReadyReason::UnconsumedInput, why);
            let message = refused.message.unwrap();
            assert!(
                message.contains("wait until the agent is idle and send again"),
                "{why}: {message}"
            );
            drop(agent);
            let mut agent = start(declare(Some(mode), true));
            let written = agent.send(CLIENT, text_prompt("next", "second", true));
            assert_eq!(
                written,
                [PROMPT_CLEAR_SPACE, CLEAR, &pasted("second")].concat(),
                "{why}"
            );
            agent.submitted("second", "two");
            agent.report("Stop", "two");
            completed(&agent.reply(CLIENT), "two");
        }
    }
}

#[test]
fn an_idle_report_before_queued_text_is_taken_up_still_counts_as_mid_turn() {
    for draft in [false, true] {
        for clear in [false, true] {
            let mut agent = Agent::working(declare(Some(MidTurnInput::Queued), clear));
            agent.send(EARLIER, text_prompt("queued", "second", false));
            agent.report("Stop", "one");
            agent.replies(EARLIER);
            assert_eq!(pane_state(&agent.screen), AgentState::Idle);
            if draft {
                agent.type_key();
                // The typed key ends the queued prompt's observation, not its claim.
                agent.screen.refresh_agent_controls();
                agent.replies(EARLIER);
            }
            if draft && !clear {
                agent.refused(NotReadyReason::UnconsumedInput, "draft at idle");
                continue;
            }
            let written = agent.send(CLIENT, text_prompt("next", "third", true));
            let expected = if draft {
                [PROMPT_CLEAR_SPACE, CLEAR, &pasted("third")].concat()
            } else {
                pasted("third")
            };
            assert_eq!(written, expected, "draft {draft}");
            agent.submitted("second", "two");
            assert!(agent.replies(CLIENT).is_empty());
            agent.report("Stop", "two");
            assert!(agent.replies(CLIENT).is_empty());
            agent.submitted("third", "three");
            agent.report("Stop", "three");
            completed(&agent.reply(CLIENT), "three");
        }
    }
}

#[test]
fn a_turn_taken_up_before_the_old_one_is_seen_to_end_never_gets_the_clear_key() {
    for draft in [false, true] {
        for clear in [false, true] {
            let mut agent = Agent::working(declare(Some(MidTurnInput::Queued), clear));
            agent.send(EARLIER, text_prompt("queued", "second", false));
            agent.submitted("second", "two");
            agent.report("Stop", "one");
            agent.replies(EARLIER);
            // Turn two runs although the late report of turn one left the agent idle.
            assert_eq!(pane_state(&agent.screen), AgentState::Idle);
            if draft {
                agent.type_key();
                agent.screen.refresh_agent_controls();
                agent.replies(EARLIER);
            }
            if draft && !clear {
                agent.refused(NotReadyReason::UnresolvedTurn, "draft beside turn two");
                // Once the turn is known to be over, the draft is replaced as usual.
                agent.report("Interrupt", "two");
                agent.replies(EARLIER);
            }
            let written = agent.send(CLIENT, text_prompt("next", "third", true));
            let expected = if draft {
                [PROMPT_CLEAR_SPACE, CLEAR, &pasted("third")].concat()
            } else {
                pasted("third")
            };
            assert_eq!(written, expected, "draft {draft} clear {clear}");
            agent.report("Stop", "two");
            assert!(agent.replies(CLIENT).is_empty());
            agent.submitted("third", "three");
            agent.report("Stop", "three");
            completed(&agent.reply(CLIENT), "three");
        }
    }
}

#[test]
fn a_turn_taken_up_during_preparation_never_gets_the_clear_key_after_a_late_stop() {
    let mut agent = Agent::working(declare(Some(MidTurnInput::Queued), false));
    agent.send(EARLIER, text_prompt("queued", "second", false));
    agent.report("Stop", "one");
    agent.replies(EARLIER);
    let quiet = Instant::now() + Duration::from_secs(5);
    agent.begin(CLIENT, text_prompt("next", "third", true), quiet);
    agent.submitted("second", "two");
    agent.report("Stop", "one");
    assert_eq!(pane_state(&agent.screen), AgentState::Idle);
    assert_eq!(finish_paste(&agent.writes), PROMPT_CLEAR_SPACE);
    assert_eq!(agent.advance(quiet), pasted("third"));
    agent.report("Stop", "two");
    assert!(agent.replies(CLIENT).is_empty());
    agent.submitted(" third", "three");
    agent.report("Stop", "three");
    completed(&agent.reply(CLIENT), "three");
}

#[test]
fn an_idle_wait_and_a_prompt_agree_when_queued_text_was_never_taken_up() {
    for mode in MODES {
        let mut agent = Agent::working(declare(Some(mode), false));
        agent.send(EARLIER, text_prompt("queued", "second", false));
        agent.report("Stop", "one");
        agent.type_key();
        agent.screen.refresh_agent_controls();
        agent.replies(EARLIER);
        agent.begin(CLIENT, wait(AgentState::Idle), Instant::now());
        assert!(agent.replies(CLIENT).is_empty(), "{mode:?}: still in doubt");
        agent.refused_for(EARLIER, NotReadyReason::UnconsumedInput, "still in doubt");
        // Quiet ends the doubt for both.
        let quiet = Instant::now() + Duration::from_secs(5);
        agent.screen.refresh_agent_controls_at(quiet);
        assert_eq!(agent.reply(CLIENT).outcome, AgentOutcome::Ok, "{mode:?}");
        agent.begin(CLIENT, text_prompt("next", "third", true), quiet);
        let written = agent.advance(quiet);
        assert_eq!(
            written,
            [PROMPT_CLEAR_SPACE, CLEAR, &pasted("third")].concat(),
            "{mode:?}"
        );
        agent.submitted("third", "two");
        agent.report("Stop", "two");
        completed(&agent.reply(CLIENT), "two");
    }
}

#[test]
fn text_left_unsent_behind_a_queued_prompt_is_a_draft() {
    let interrupted = ClientId::new(3);
    for mode in MODES {
        for clear in [false, true] {
            for disconnect in [false, true] {
                for taken_up in [false, true] {
                    let why = format!(
                        "{mode:?} clear {clear} disconnect {disconnect} taken up {taken_up}"
                    );
                    let mut agent = Agent::working(declare(Some(mode), clear));
                    agent.send(EARLIER, text_prompt("queued", "second", false));
                    let mut unsent = text_prompt("unsent", "third", true);
                    if let AgentRequest::Prompt { timeout_ms, .. } = &mut unsent
                        && !disconnect
                    {
                        *timeout_ms = 50;
                    }
                    let now = Instant::now();
                    agent.begin(interrupted, unsent, now);
                    if disconnect {
                        agent.screen.detach_agent_controls(interrupted);
                    }
                    assert_eq!(agent.advance(now), b"\x1b[200~third\x1b[201~", "{why}");
                    let turn = if mode == MidTurnInput::Joins {
                        "one"
                    } else {
                        "two"
                    };
                    if taken_up {
                        if mode == MidTurnInput::Queued {
                            agent.report("Stop", "one");
                        }
                        // Accepting the earlier text says nothing about the later one.
                        agent.submitted("second", turn);
                    }
                    agent.replies(EARLIER);
                    let written = agent.send(CLIENT, text_prompt("next", "fourth", true));
                    if clear {
                        assert_eq!(
                            written,
                            [PROMPT_CLEAR_SPACE, CLEAR, &pasted("fourth")].concat(),
                            "{why}"
                        );
                        assert!(agent.replies(CLIENT).is_empty(), "{why}");
                    } else {
                        assert!(written.is_empty(), "{why}: {written:?}");
                        let refused = agent.reply(CLIENT);
                        assert_eq!(refused.outcome, AgentOutcome::Rejected, "{why}");
                        let message = refused.message.unwrap();
                        assert!(message.contains("unconsumed terminal input"), "{message}");
                    }
                }
            }
        }
    }
}

#[test]
fn a_turn_that_starts_during_preparation_applies_the_same_draft_rules() {
    for mode in MODES {
        for draft in [false, true] {
            for clear in [false, true] {
                let why = format!("{mode:?} draft {draft} clear {clear}");
                let mut agent = Agent::idle(declare(Some(mode), clear));
                if draft {
                    agent.type_key();
                }
                let now = Instant::now();
                agent.begin(CLIENT, text_prompt("next", "second", true), now);
                // The turn starts before the marker's write completes, so before any clear key.
                agent.submitted("started elsewhere", "one");
                assert_eq!(finish_paste(&agent.writes), PROMPT_CLEAR_SPACE, "{why}");
                let written = agent.advance(now);
                if draft && !clear {
                    assert!(written.is_empty(), "{why}: {written:?}");
                    let refused = agent.reply(CLIENT);
                    assert_eq!(refused.outcome, AgentOutcome::Rejected);
                    assert_eq!(refused.prompt_delivery, Some(PromptDelivery::NotSent));
                    assert_eq!(
                        refused.agents[0].not_ready_reason,
                        Some(NotReadyReason::UnconsumedInput)
                    );
                    let message = refused.message.unwrap();
                    assert!(message.contains("Partial input may remain"), "{message}");
                    continue;
                }
                let expected = if clear {
                    [CLEAR, &pasted("second")].concat()
                } else {
                    pasted("second")
                };
                assert_eq!(written, expected, "{why}");
                let turn = if mode == MidTurnInput::Joins {
                    "one"
                } else {
                    agent.report("Stop", "one");
                    assert!(agent.replies(CLIENT).is_empty(), "{why}");
                    "two"
                };
                // The marker's space arrives in front of the text.
                agent.submitted(" second", turn);
                agent.report("Stop", turn);
                completed(&agent.reply(CLIENT), turn);
            }
        }
    }
}

#[test]
fn an_undeclared_provider_still_stops_when_a_turn_starts_during_preparation() {
    let mut agent = Agent::idle(declare(None, false));
    let now = Instant::now();
    agent.begin(CLIENT, text_prompt("next", "second", true), now);
    agent.submitted("started elsewhere", "one");
    assert_eq!(finish_paste(&agent.writes), PROMPT_CLEAR_SPACE);
    assert!(agent.advance(now).is_empty());
    assert_eq!(agent.reply(CLIENT).outcome, AgentOutcome::Interrupted);
}

#[test]
fn an_open_dialog_refuses_prompts_and_never_receives_the_submit_key() {
    for mode in MODES {
        let mut agent = Agent::working(declare(Some(mode), true));
        let now = Instant::now();
        agent.begin(CLIENT, text_prompt("next", "second", true), now);
        assert_eq!(finish_paste(&agent.writes), b"\x1b[200~second\x1b[201~");
        agent.report("PermissionRequest", "one");
        agent.replies(EARLIER);
        assert!(agent.advance(now).is_empty(), "no submit key");
        assert_eq!(agent.reply(CLIENT).outcome, AgentOutcome::Interrupted);
        drop(agent);

        let mut agent = Agent::working(declare(Some(mode), true));
        agent.report("PermissionRequest", "one");
        agent.replies(EARLIER);
        agent.refused(NotReadyReason::NotIdle, "open dialog");
        // A tracked answer is not a draft, so the prompt goes straight in afterwards.
        agent
            .screen
            .agent_control(send_keys(vec![BareKey::Char('y')]), EARLIER);
        assert_eq!(finish_paste(&agent.writes), b"y");
        agent.report("PostToolUse", "one");
        let written = agent.send(CLIENT, text_prompt("next", "second", true));
        assert_eq!(written, pasted("second"));
    }
}

#[test]
fn a_prompt_keeps_the_declaration_it_was_admitted_with() {
    for mode in MODES {
        let turn = if mode == MidTurnInput::Joins {
            "one"
        } else {
            "two"
        };
        let mut agent = Agent::working(declare(Some(mode), false));
        let now = Instant::now();
        agent.begin(CLIENT, text_prompt("next", "second", true), now);
        register(OWNER, declare(None, false)).unwrap();
        assert_eq!(agent.advance(now), pasted("second"), "{mode:?}");
        if mode == MidTurnInput::Queued {
            agent.submitted("second", "one");
            agent.report("Stop", "one");
            completed(&agent.reply(EARLIER), "one");
            assert!(agent.replies(CLIENT).is_empty());
        }
        agent.submitted("second", turn);
        agent.report("Stop", turn);
        completed(&agent.reply(CLIENT), turn);
        if mode == MidTurnInput::Joins {
            completed(&agent.reply(EARLIER), "one");
        }
    }
}

#[test]
fn a_held_prompt_is_released_with_the_provider_it_was_held_under() {
    let mut agent = Agent::idle(declare(Some(MidTurnInput::Queued), false));
    agent.send(EARLIER, text_prompt("earlier", "first", true));
    let now = Instant::now();
    agent.begin(CLIENT, text_prompt("next", "second", true), now);
    assert!(finish_paste(&agent.writes).is_empty());
    assert!(agent.replies(CLIENT).is_empty(), "held");
    let mut changed = declare(None, false);
    changed.input.as_mut().unwrap().paste_prefix = "Changed: ".into();
    register(OWNER, changed).unwrap();
    agent.submitted("first", "one");
    let mut written = finish_paste(&agent.writes);
    written.extend(agent.advance(Instant::now()));
    assert_eq!(written, pasted("second"));
    agent.report("Stop", "one");
    completed(&agent.reply(EARLIER), "one");
    agent.submitted("second", "two");
    agent.report("Stop", "two");
    completed(&agent.reply(CLIENT), "two");
}

#[test]
fn a_later_declaration_does_not_end_the_earlier_prompts_observation() {
    let mut agent = Agent::working(declare(None, false));
    register(OWNER, declare(Some(MidTurnInput::Joins), false)).unwrap();
    let written = agent.send(CLIENT, text_prompt("next", "second", true));
    assert_eq!(written, pasted("second"));
    assert!(agent.replies(EARLIER).is_empty());
    agent.submitted("second", "one");
    agent.report("Stop", "one");
    completed(&agent.reply(EARLIER), "one");
    completed(&agent.reply(CLIENT), "one");
}

#[test]
fn a_web_prompt_to_a_busy_plugin_agent_is_answered_as_steered() {
    for mode in MODES {
        let mut agent = Agent::working(declare(Some(mode), false));
        let written = agent.send(CLIENT, web_prompt(KIND, "web", "second"));
        assert_eq!(written, pasted("second"));
        let answer = agent.reply(CLIENT);
        assert_eq!(answer.outcome, AgentOutcome::Steered);
        assert!(!answer.acknowledged);
        assert!(agent.replies(EARLIER).is_empty());
    }
}

fn with_reset(mode: MidTurnInput) -> AgentProvider {
    let mut provider = declare(Some(mode), false);
    let input = provider.input.as_mut().unwrap();
    input.slash_commands = true;
    input.reset_command = Some("/new".into());
    provider
}

fn in_next(name: &str, turn: &str, text: Option<&str>) -> AgentHook {
    let mut fields = json!({"turn_id": turn, "session_id": "next-conversation"});
    if let Some(text) = text {
        fields["prompt"] = text.into();
    }
    with_fields(&hook(name), fields)
}

#[test]
fn a_reset_is_refused_beside_a_turn_even_if_text_is_accepted() {
    for mode in MODES {
        for web in [false, true] {
            for behind_idle in [false, true] {
                let why = format!("{mode:?} web {web} behind idle {behind_idle}");
                let mut agent = Agent::working(with_reset(mode));
                if behind_idle {
                    agent.send(EARLIER, text_prompt("queued", "second", false));
                    agent.report("Stop", "one");
                    assert_eq!(pane_state(&agent.screen), AgentState::Idle);
                }
                agent.replies(EARLIER);
                let written = agent.send(
                    CLIENT,
                    if web {
                        web_prompt(KIND, "reset", "/new")
                    } else {
                        text_prompt("reset", "/new", true)
                    },
                );
                assert!(written.is_empty(), "{why}: {written:?}");
                assert_eq!(agent.reply(CLIENT).outcome, AgentOutcome::Rejected, "{why}");
            }
        }
    }
}

#[test]
fn a_reset_is_not_sent_when_a_turn_starts_during_its_preparation() {
    for web in [false, true] {
        let mut agent = Agent::idle(with_reset(MidTurnInput::Queued));
        let now = Instant::now();
        let request = if web {
            web_prompt(KIND, "reset", "/new")
        } else {
            text_prompt("reset", "/new", true)
        };
        agent.begin(CLIENT, request, now);
        agent.submitted("started elsewhere", "one");
        assert_eq!(finish_paste(&agent.writes), PROMPT_CLEAR_SPACE);
        assert!(agent.advance(now).is_empty(), "web {web}");
        assert_eq!(agent.reply(CLIENT).outcome, AgentOutcome::Interrupted);
    }
}

#[test]
fn mid_turn_prompts_work_in_the_conversation_that_a_reset_started() {
    for mode in MODES {
        for web in [false, true] {
            let mut agent = Agent::idle(with_reset(mode));
            let mut now = Instant::now();
            let request = if web {
                web_prompt(KIND, "reset", "/new")
            } else {
                text_prompt("reset", "/new", true)
            };
            agent.begin(EARLIER, request, now);
            let written = agent.advance(now);
            assert!(written.ends_with(b"/new\r"), "{written:?}");
            now += Duration::from_secs(5);
            agent.screen.refresh_agent_controls_at(now);
            assert_eq!(agent.reply(EARLIER).outcome, AgentOutcome::CommandSent);
            // The agent reports its new conversation only with this prompt.
            agent.begin(EARLIER, text_prompt("first", "first", true), now);
            assert!(agent.advance(now).ends_with(&pasted("first")));
            let screen = &mut agent.screen;
            report_kind(
                screen,
                KIND,
                in_next("UserPromptSubmit", "one", Some("first")),
            );
            assert!(agent.replies(EARLIER).is_empty());
            let written = agent.send(CLIENT, text_prompt("next", "second", true));
            assert_eq!(written, pasted("second"), "{mode:?} web {web}");
            let screen = &mut agent.screen;
            let turn = if mode == MidTurnInput::Joins {
                report_kind(
                    screen,
                    KIND,
                    in_next("UserPromptSubmit", "one", Some("second")),
                );
                "one"
            } else {
                "two"
            };
            report_kind(screen, KIND, in_next("Stop", "one", None));
            completed(&agent.reply(EARLIER), "one");
            if mode == MidTurnInput::Queued {
                assert!(agent.replies(CLIENT).is_empty());
                let screen = &mut agent.screen;
                report_kind(
                    screen,
                    KIND,
                    in_next("UserPromptSubmit", turn, Some("second")),
                );
                report_kind(screen, KIND, in_next("Stop", turn, None));
            }
            completed(&agent.reply(CLIENT), turn);
        }
    }
}

#[test]
fn a_queued_prompt_that_follows_a_reset_may_reuse_the_old_turn_id() {
    let mut provider = with_reset(MidTurnInput::Queued);
    // Without a safe clear key, what the reset may have left behind refuses the prompt.
    provider.input.as_mut().unwrap().clear_key_mid_turn = true;
    let mut agent = Agent::idle(provider);
    agent.submitted("typed", "one");
    agent.report("Stop", "one");
    let mut now = Instant::now();
    agent.begin(EARLIER, text_prompt("reset", "/new", true), now);
    assert!(agent.advance(now).ends_with(b"/new\r"));
    now += Duration::from_secs(5);
    agent.screen.refresh_agent_controls_at(now);
    assert_eq!(agent.reply(EARLIER).outcome, AgentOutcome::CommandSent);
    // The old conversation still reports work, so the prompt is sent beside a turn.
    agent.begin(CLIENT, text_prompt("next", "second", true), now);
    agent.report("PreToolUse", "one");
    assert_eq!(pane_state(&agent.screen), AgentState::Busy);
    let written = agent.advance(now);
    assert_eq!(
        written,
        [PROMPT_CLEAR_SPACE, CLEAR, &pasted("second")].concat()
    );
    let screen = &mut agent.screen;
    report_kind(
        screen,
        KIND,
        in_next("UserPromptSubmit", "one", Some("second")),
    );
    report_kind(screen, KIND, in_next("Stop", "one", None));
    completed(&agent.reply(CLIENT), "one");
}

#[test]
fn clear_draft_never_presses_the_clear_key_into_a_turn_behind_an_idle_report() {
    let mut agent = Agent::working(declare(Some(MidTurnInput::Queued), false));
    let composer = with_fields(
        &hook("Composer"),
        json!({"composer": {"state": "not_empty"}}),
    );
    let mut queued = text_prompt("queued", "second", true);
    if let AgentRequest::Prompt { timeout_ms, .. } = &mut queued {
        *timeout_ms = 1_000;
    }
    agent.send(CLIENT, queued);
    assert_eq!(agent.reply(CLIENT).outcome, AgentOutcome::TimedOut);
    agent.submitted("second", "two");
    agent.report("Stop", "one");
    agent.replies(EARLIER);
    assert_eq!(pane_state(&agent.screen), AgentState::Idle);
    report_kind(&mut agent.screen, KIND, composer);
    let request = draft_request(&agent.screen);
    let now = Instant::now() + Duration::from_secs(5);
    agent.begin(CLIENT, request, now);
    assert!(agent.advance(now).is_empty());
    let refused = agent.reply(CLIENT);
    assert_eq!(refused.outcome, AgentOutcome::Rejected);
    let message = refused.message.unwrap();
    assert!(message.contains("may still run a turn"), "{message}");
}
