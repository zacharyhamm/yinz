//! `agent clear-draft` for agents whose provider a plugin registered.
use super::agent_control::*;
use super::*;
use crate::hook_fixtures::with_fields;
use crate::screen::agent_control::Reply;
use serde_json::json;
use std::time::{Duration, Instant};
use yinz_types::agent::control::{AgentOutcome, AgentRequest, AgentResponse};
use yinz_types::agent::provider::{register, unregister_owner, AgentInput, AgentProvider};
use yinz_types::agent::{AgentHook, AgentState};
use yinz_types::keys::BareKey;

const KEY: &[u8] = &[21];
const OLD_MARKER: &str = "yz00000000";

/// A pane that runs an agent whose provider is not built in, registered until the test ends.
struct Agent {
    kind: &'static str,
    owner: u64,
    screen: Screen,
    messages: CapturedClientMessages,
    writes: Receiver<(PtyWriteInstruction, ErrorContext)>,
}

impl Drop for Agent {
    fn drop(&mut self) {
        unregister_owner(self.owner);
    }
}

fn composer(name: &str, state: &str, marker: Option<&str>) -> AgentHook {
    let mut report = json!({"state": state});
    if let Some(marker) = marker {
        report["marker"] = marker.into();
    }
    with_fields(&hook(name), json!({"composer": report}))
}

impl Agent {
    /// An idle agent whose hook has said nothing about its composer.
    fn silent(kind: &'static str, owner: u64, input: bool) -> Self {
        register(
            owner,
            AgentProvider {
                kind: kind.into(),
                executable: kind.into(),
                input: input.then(|| AgentInput {
                    clear_key: "Ctrl u".into(),
                    ..Default::default()
                }),
                ..Default::default()
            },
        )
        .unwrap();
        let (screen, messages, writes) = setup(kind);
        let mut agent = Self {
            kind,
            owner,
            screen,
            messages,
            writes,
        };
        agent.report(hook("SessionStart"));
        agent
    }

    /// An idle agent whose hook reported a draft.
    fn new(kind: &'static str, owner: u64) -> Self {
        let mut agent = Self::silent(kind, owner, true);
        agent.report(composer("Composer", "not_empty", None));
        agent
    }

    fn report(&mut self, hook: AgentHook) {
        report_kind(&mut self.screen, self.kind, hook);
    }

    fn supported(&self) -> bool {
        self.screen.agent_status_for_test().clear_draft_supported
    }

    fn written(&self) -> Vec<u8> {
        finish_paste(&self.writes)
    }

    /// Acknowledge what was written, and let the operation see it.
    fn deliver(&mut self) -> Vec<u8> {
        let written = self.written();
        self.screen.refresh_agent_controls();
        written
    }

    fn request(&mut self, request: AgentRequest, now: Instant) {
        self.screen
            .agent_control_at(request, Reply::Client(CLIENT), now);
    }

    fn reply(&self) -> Option<AgentResponse> {
        replies(&self.messages, CLIENT).pop()
    }

    /// Start clearing and return the marker once its paste was delivered.
    fn start(&mut self) -> String {
        let request = draft_request(&self.screen);
        self.request(request, Instant::now());
        self.marker()
    }

    fn marker(&mut self) -> String {
        let written = String::from_utf8(self.deliver()).unwrap();
        let marker = written
            .strip_prefix("\x1b[200~")
            .and_then(|text| text.strip_suffix("\x1b[201~"))
            .unwrap_or_else(|| panic!("{written:?}"));
        assert!(yinz_types::agent::composer::is_marker(marker), "{marker}");
        assert!(self.reply().is_none());
        marker.to_owned()
    }

    /// Start clearing and report the marker, so that the clear key is sent and delivered.
    fn start_and_send_key(&mut self) -> String {
        let marker = self.start();
        self.report(composer("Composer", "not_empty", Some(&marker)));
        assert_eq!(self.deliver(), KEY);
        assert!(self.reply().is_none());
        marker
    }

    fn refused(&mut self, request: AgentRequest, now: Instant, reason: &str) {
        self.request(request, now);
        let refused = self.reply().expect(reason);
        assert_eq!(refused.outcome, AgentOutcome::Rejected, "{reason}");
        let message = refused.message.unwrap();
        assert!(message.contains(reason), "{reason}: {message}");
        assert!(self.written().is_empty(), "{reason}");
    }

    fn fails(&self, outcome: AgentOutcome, reason: &str, key: bool) {
        let failed = self.reply().expect(reason);
        assert_eq!(failed.outcome, outcome, "{reason}");
        let message = failed.message.unwrap();
        assert!(message.contains(reason), "{reason}: {message}");
        assert!(message.contains("may remain"), "{message}");
        assert_eq!(
            message.contains("did not send the clear key"),
            !key,
            "{message}"
        );
        assert_ne!(
            self.screen.agent_status_for_test().not_ready_reason,
            Some(yinz_types::agent::control::NotReadyReason::ClearingDraft)
        );
        assert!(self.written().is_empty());
    }
}

fn interrupted(mut request: AgentRequest) -> AgentRequest {
    if let AgentRequest::ClearDraft { interrupted, .. } = &mut request {
        *interrupted = true;
    }
    request
}

#[test]
fn plugin_clear_draft_succeeds_only_after_the_marked_composer_is_reported_empty() {
    // The last report can predate newer input, so an empty one changes nothing.
    for (kind, owner, last) in [
        ("clear-success-test", 71_201, "not_empty"),
        ("clear-empty-test", 71_202, "empty"),
    ] {
        let mut agent = Agent::silent(kind, owner, true);
        agent.report(composer("Composer", last, None));
        assert!(agent.supported());
        let marker = agent.start_and_send_key();
        agent.report(composer("Composer", "empty", Some(&marker)));
        let cleared = agent.reply().expect(last);
        assert_eq!(cleared.outcome, AgentOutcome::Ok, "{last}");
        assert!(cleared.message.unwrap().contains("hook reported"));
        assert!(cleared.agents[0].ready, "{last}");
        assert!(agent.written().is_empty());
    }
}

#[test]
fn plugin_clear_draft_refuses_without_input_settings_or_a_composer_report() {
    let now = Instant::now();
    let mut agent = Agent::silent("clear-no-input-test", 71_203, false);
    agent.report(composer("Composer", "not_empty", None));
    assert!(!agent.supported());
    let request = draft_request(&agent.screen);
    agent.refused(request, now, "no input settings");

    let mut agent = Agent::silent("clear-old-hook-test", 71_204, true);
    let ignored = [
        hook("Stop"),
        with_fields(
            &composer("Composer", "not_empty", None),
            json!({"session_id": "other"}),
        ),
        with_fields(
            &composer("Composer", "not_empty", None),
            json!({"agent_id": "worker"}),
        ),
        with_fields(
            &composer("Composer", "not_empty", None),
            json!({"archive_only": true}),
        ),
    ];
    for report in ignored {
        agent.report(report);
        assert!(!agent.supported());
        let request = draft_request(&agent.screen);
        agent.refused(request, now, "has not reported its composer");
    }
    // A report belongs to its conversation.
    agent.report(composer("Composer", "not_empty", None));
    assert!(agent.supported());
    agent.report(with_fields(
        &hook("SessionStart"),
        json!({"session_id": "next"}),
    ));
    assert!(!agent.supported());
}

#[test]
fn plugin_clear_draft_never_sends_the_key_without_the_marker_report() {
    let mut agent = Agent::new("clear-no-marker-test", 71_205);
    agent.start();
    for report in [
        composer("Composer", "not_empty", None),
        composer("Composer", "not_empty", Some(OLD_MARKER)),
        composer("Composer", "empty", None),
        composer("Composer", "empty", Some(OLD_MARKER)),
    ] {
        agent.report(report);
        assert!(agent.deliver().is_empty());
        assert!(agent.reply().is_none());
    }
    agent
        .screen
        .refresh_agent_controls_at(Instant::now() + Duration::from_secs(31));
    agent.fails(AgentOutcome::TimedOut, "timed out", false);
    assert!(!agent.screen.agent_status_for_test().ready);
}

#[test]
fn plugin_clear_draft_stops_when_the_marked_composer_empties_before_the_key() {
    let mut agent = Agent::new("clear-emptied-test", 71_206);
    let marker = agent.start();
    agent.report(composer("Composer", "empty", Some(&marker)));
    agent.fails(AgentOutcome::Interrupted, "was emptied before", false);
    // The delayed report of the marker cannot revive the operation.
    agent.report(composer("Composer", "not_empty", Some(&marker)));
    assert!(agent.deliver().is_empty());
}

#[test]
fn plugin_clear_draft_ignores_empty_reports_that_do_not_follow_the_key() {
    let mut agent = Agent::new("clear-stale-test", 71_207);
    let marker = agent.start();
    agent.report(composer("Composer", "not_empty", Some(&marker)));
    // The key is queued but not written, so this report cannot be its result.
    agent.report(composer("Composer", "empty", Some(&marker)));
    assert_eq!(agent.deliver(), KEY);
    for report in [
        composer("Composer", "empty", None),
        composer("Composer", "empty", Some(OLD_MARKER)),
        composer("Composer", "not_empty", Some(&marker)),
    ] {
        agent.report(report);
        assert!(agent.deliver().is_empty());
        assert!(agent.reply().is_none());
    }
    agent
        .screen
        .refresh_agent_controls_at(Instant::now() + Duration::from_secs(31));
    agent.fails(AgentOutcome::TimedOut, "timed out", true);
    // A report after the deadline proves nothing to a caller that already has its answer.
    agent.report(composer("Composer", "empty", Some(&marker)));
    assert!(agent.reply().is_none());
    assert!(!agent.screen.agent_status_for_test().ready);
}

#[test]
fn plugin_clear_draft_keeps_every_guard() {
    let mut agent = Agent::new("clear-guard-test", 71_208);
    let now = Instant::now();
    let request = draft_request(&agent.screen);
    let AgentRequest::ClearDraft { input_revision, .. } = request else {
        unreachable!()
    };
    let with = |confirmed: bool, revision: u64, timeout_ms: u64| AgentRequest::ClearDraft {
        pane_id: PANE,
        expected_session_id: "conversation".into(),
        input_revision: revision,
        confirm_discard: confirmed,
        interrupted: false,
        timeout_ms,
    };
    agent.refused(
        with(false, input_revision, 30_000),
        now,
        "--confirm-discard",
    );
    agent.refused(
        with(true, input_revision + 1, 30_000),
        now,
        "revision changed",
    );
    agent.refused(with(true, input_revision, 0), now, "timeout must be");
    let mut other = request.clone();
    if let AgentRequest::ClearDraft {
        expected_session_id,
        ..
    } = &mut other
    {
        *expected_session_id = "other".into();
    }
    agent.request(other, now);
    assert_eq!(agent.reply().unwrap().outcome, AgentOutcome::TargetChanged);
    assert!(agent.written().is_empty());

    let work = |state: &str| {
        with_fields(
            &hook("BackgroundWork"),
            json!({"background_work": {"state": state}}),
        )
    };
    agent.report(work("running"));
    agent.refused(request.clone(), now, "background work is still running");
    agent.report(work("ended"));
    agent.report(hook("UserPromptSubmit"));
    agent.refused(request.clone(), now, "requires idle state");
    agent.refused(
        interrupted(request),
        now,
        "input after the last lifecycle report",
    );
    agent.report(hook("Stop"));

    agent
        .screen
        .agent_control(send_keys(vec![BareKey::Char('x')]), CLIENT);
    agent.reply();
    agent.written();
    let typed = Instant::now();
    let request = draft_request(&agent.screen);
    agent.refused(request.clone(), typed, "three seconds");
    let later = typed + Duration::from_secs(4);
    agent.refused(request, later, "no fresh composer output");
    agent.screen.agent_control(prompt(false), CLIENT);
    let request = draft_request(&agent.screen);
    agent.request(request, later);
    let busy = agent.reply().unwrap();
    assert_eq!(busy.outcome, AgentOutcome::Rejected);
    assert_eq!(
        busy.message.as_deref(),
        Some("the composer is being cleared")
    );
}

#[test]
fn plugin_clear_draft_refuses_a_submission_in_flight() {
    let mut agent = Agent::new("clear-flight-test", 71_209);
    agent
        .screen
        .agent_control_with_clear(prompt(false), CLIENT, &agent.writes);
    let request = draft_request(&agent.screen);
    agent.request(request, Instant::now() + Duration::from_secs(4));
    let refused = agent.reply().unwrap();
    assert_eq!(refused.outcome, AgentOutcome::Rejected);
    assert!(refused.message.unwrap().contains("still in flight"));
}

#[test]
fn plugin_clear_draft_recovers_an_interrupted_agent_after_a_composer_report() {
    let mut agent = Agent::new("clear-interrupted-test", 71_210);
    agent.report(hook("UserPromptSubmit"));
    send_esc(&mut agent.screen, &agent.messages);
    agent.written();
    // Typing a draft reports the composer. That is no sign that the agent still works.
    agent.report(composer("Composer", "not_empty", None));
    let now = Instant::now() + Duration::from_secs(4);
    agent.screen.core.pane_output_activity.insert(PANE, now);
    let request = interrupted(draft_request(&agent.screen));
    agent.request(request, now);
    let marker = agent.marker();
    agent.report(composer("Composer", "not_empty", Some(&marker)));
    assert_eq!(agent.deliver(), KEY);
    agent.report(composer("Composer", "empty", Some(&marker)));
    let cleared = agent.reply().unwrap();
    assert_eq!(cleared.outcome, AgentOutcome::Ok);
    assert_eq!(cleared.agents[0].agent.state, AgentState::Idle);
}

#[test]
fn plugin_clear_draft_is_cancelled_by_other_activity_and_input() {
    let start = |key: bool| {
        let mut agent = Agent::new("clear-cancel-test", 71_211);
        let marker = if key {
            agent.start_and_send_key()
        } else {
            agent.start()
        };
        (agent, marker)
    };
    for (case, report) in [
        ("state", hook("Stop")),
        ("stateless", hook("Unrecognized")),
        ("composer on a state", composer("Stop", "not_empty", None)),
        (
            "background work",
            with_fields(
                &hook("BackgroundWork"),
                json!({"background_work": {"state": "ended"}}),
            ),
        ),
        (
            "composer on background work",
            with_fields(
                &composer("Composer", "not_empty", None),
                json!({"background_work": {"state": "ended"}}),
            ),
        ),
        (
            "worker",
            with_fields(
                &composer("Composer", "not_empty", None),
                json!({"agent_id": "worker"}),
            ),
        ),
    ] {
        for key in [false, true] {
            let (mut agent, _marker) = start(key);
            agent.report(report.clone());
            assert!(agent.written().is_empty(), "{case}");
            agent.fails(AgentOutcome::Interrupted, "activity changed", key);
        }
    }
    for key in [false, true] {
        let (mut agent, marker) = start(key);
        agent
            .screen
            .agent_control(send_keys(vec![BareKey::Char('x')]), ClientId::new(2));
        agent.written();
        agent.report(composer(
            "Composer",
            if key { "empty" } else { "not_empty" },
            Some(&marker),
        ));
        agent.fails(AgentOutcome::Interrupted, "new terminal input", key);
    }
}

#[test]
fn plugin_clear_draft_reports_failed_writes() {
    let fail = |agent: &Agent| {
        for (instruction, _) in agent.writes.try_iter() {
            if let PtyWriteInstruction::Write(_, _, Some(mut completion)) = instruction {
                completion.set_error_message("partial write failed".into());
            }
        }
    };
    let mut agent = Agent::new("clear-write-test", 71_212);
    let request = draft_request(&agent.screen);
    agent.request(request, Instant::now());
    fail(&agent);
    agent.screen.refresh_agent_controls();
    agent.fails(AgentOutcome::Failed, "partial write failed", false);

    drop(agent);
    let mut agent = Agent::new("clear-write-test", 71_212);
    let marker = agent.start();
    agent.report(composer("Composer", "not_empty", Some(&marker)));
    fail(&agent);
    agent.screen.refresh_agent_controls();
    agent.fails(AgentOutcome::Failed, "partial write failed", true);
}

#[test]
fn plugin_clear_draft_ignores_composer_reports_from_builtin_agents() {
    for kind in ["claude", "codex", "pi", "muse", "agy"] {
        let (mut screen, messages, writes) = setup(kind);
        report_kind(&mut screen, kind, hook("SessionStart"));
        report_kind(&mut screen, kind, composer("Composer", "not_empty", None));
        assert!(!screen.agent_status_for_test().clear_draft_supported);
        screen.agent_control(draft_request(&screen), CLIENT);
        let refused = replies(&messages, CLIENT).pop().unwrap();
        assert_eq!(refused.outcome, AgentOutcome::Rejected, "{kind}");
        assert!(finish_paste(&writes).is_empty(), "{kind}");
    }
}

#[test]
fn plugin_clear_draft_composer_reports_do_not_settle_an_unconfirmed_prompt() {
    for (activity, settles) in [(false, false), (true, true)] {
        let mut agent = Agent::silent("clear-settle-test", 71_213, true);
        // The hook that creates the lifecycle can carry the report.
        agent.report(composer("SessionStart", "empty", None));
        assert!(agent.supported());
        agent
            .screen
            .agent_control_with_clear(prompt(true), CLIENT, &agent.writes);
        agent.written();
        agent
            .screen
            .refresh_agent_controls_at(Instant::now() + Duration::from_secs(31));
        let submission_id = agent.reply().unwrap().submission_id.unwrap();
        agent.report(if activity {
            composer("Stop", "empty", None)
        } else {
            composer("Composer", "empty", None)
        });
        agent.screen.agent_control(
            AgentRequest::WaitTurn {
                pane_id: PANE,
                submission_id,
                expected_session_id: None,
                timeout_ms: 60_000,
            },
            CLIENT,
        );
        // The first pass retires the claim. The second answers its waiter.
        for _ in 0..2 {
            agent
                .screen
                .refresh_agent_controls_at(Instant::now() + Duration::from_secs(10));
        }
        assert_eq!(agent.reply().is_some(), settles);
    }
}

#[test]
fn plugin_clear_draft_composer_reports_are_no_hook_activity() {
    let mut agent = Agent::silent("clear-activity-test", 71_214, true);
    let start = Instant::now();
    let later = start + Duration::from_secs(1);
    let set_time = |agent: &mut Agent| {
        agent.screen.with_pane(PANE, |pane| {
            pane.terminal_mut().unwrap().set_last_hook_at_ms(1);
        });
    };
    let observe = |agent: &mut Agent, report: AgentHook| {
        agent.screen.core.pinned_now = Some(later);
        agent.report(report);
        let pane = agent.screen.get_pane_info(PANE).unwrap();
        (
            pane.process.last_hook_at_ms != Some(1),
            agent
                .screen
                .agents
                .pane_title_hook_is_flashing(&pane, later),
        )
    };
    let with_model =
        |report: AgentHook, model: &str| with_fields(&report, json!({ "model": model }));
    agent.screen.reap_agent_hook_flashes(later);
    set_time(&mut agent);
    let report = with_model(composer("Composer", "not_empty", None), "first");
    assert_eq!(observe(&mut agent, report), (false, false));
    // The rest of the report still counts.
    assert!(agent.supported());
    let model = |agent: &Agent| {
        let tab = agent.screen.tab_containing_pane(PANE).unwrap();
        let pane = tab.get_pane_with_id(PANE).unwrap();
        pane.terminal().unwrap().agent_settings().model.clone()
    };
    assert_eq!(model(&agent).as_deref(), Some("first"));

    let background = json!({"background_work": {"state": "ended"}});
    for report in [
        composer("Stop", "empty", None),
        hook("Unrecognized"),
        with_fields(&composer("Composer", "empty", None), background),
    ] {
        agent.screen.agents.clear_hook_flash(PANE);
        set_time(&mut agent);
        assert_eq!(observe(&mut agent, report), (true, true));
    }
}
