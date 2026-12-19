use super::*;
use crate::state::tests::{pane, payload, publish, report, settle, state, subscribe, tab, TERM};
use agent_proto::location::Location;
use agent_proto::wire::{AGENT_COUNTS, AGENT_SNAPSHOT};
use serde_json::{json, Value};
use yinz_tile::prelude::program_status::{ProgramState, ProgramStatusRecord};

const INTERVAL: ElapsedMillis = ElapsedMillis::new(6000);

pub(crate) fn hook(fields: Value) -> Observation {
    let raw = fields.to_string();
    let hook = serde_json::from_str::<AgentHook>(&raw).unwrap();
    Observation::Hook(AgentEvent::from_hook("claude", TERM, &hook, raw))
}

pub(crate) fn question(conversation: &str, text: &str) -> Observation {
    hook(json!({
        "hook_event_name": "PreToolUse",
        "session_id": conversation,
        "cwd": "/work/",
        "tool_name": "AskUserQuestion",
        "tool_input": {"questions":[{"question": text}]},
    }))
}

fn notification(conversation: &str) -> Observation {
    hook(json!({
        "hook_event_name": "Notification",
        "session_id": conversation,
        "notification_type": "permission_prompt",
        "message": "Generic permission prompt",
    }))
}

pub(crate) fn submission(conversation: &str, prompt: Value) -> Observation {
    hook(json!({
        "hook_event_name": "UserPromptSubmit", "session_id": conversation, "prompt": prompt,
    }))
}

pub(crate) fn session_end(conversation: &str) -> Observation {
    hook(json!({"hook_event_name": "SessionEnd", "session_id": conversation}))
}

fn prompt(conversation: &str, submitted: Option<&str>) -> (TerminalId, PaneChange) {
    (
        TERM,
        PaneChange::Prompt {
            conversation: conversation.into(),
            submitted: submitted.map(str::to_owned),
        },
    )
}

/// A Claude pane whose provider reported an idle conversation.
pub(crate) fn reported(conversation: &str) -> PaneInfo {
    let mut terminal = pane(TERM, "shell", Some("claude"));
    let mut agent = agents::registered_agent("claude", None);
    agent.source = AgentSource::Reported;
    agent.session_id = Some(conversation.into());
    terminal.process.agent = Some(agent);
    terminal
}

pub(crate) fn command(argv: &[&str], is_foreground: bool) -> Observation {
    Observation::Command {
        pane: TERM,
        argv: argv.iter().map(|arg| (*arg).into()).collect(),
        is_foreground,
    }
}

fn lookup(argv: Option<&[&str]>) -> Observation {
    Observation::CommandLookup {
        pane: TERM,
        argv: argv.map(|argv| argv.iter().map(|arg| (*arg).into()).collect()),
    }
}

#[test]
fn fresh_command_lookup_confirms_shell_return_and_foreground_tools_preserve_latch() {
    let mut state = state();
    let agent = pane(TERM, "terminal", Some("codex"));
    settle(&mut state, vec![agent.clone()]);
    state.observe_event(command(&["git", "status"], true));
    assert!(state
        .observe_event(lookup(Some(&["git", "status"])))
        .panes
        .is_empty());
    assert_eq!(
        state.snapshot().panes.as_ref().unwrap()[0]
            .detected
            .as_deref(),
        Some("codex")
    );
    assert!(!state.pending_release.contains(&TERM.get()));

    for shell in [&[][..], &["/bin/bash", "-l"][..]] {
        state.stage_panes(report([(0, vec![agent.clone()])]));
        state.observe_event(command(shell, false));
        state.settle_tabs(&[tab(0, TabId::new(10), true)]);
        assert!(state.pending_release.contains(&TERM.get()));
        let expected = (!shell.is_empty()).then(|| shell.join(" "));
        for evidence in [None, Some(&[][..])] {
            assert!(state.observe_event(lookup(evidence)).panes.is_empty());
            let terminal = &state.snapshot().panes.as_ref().unwrap()[0];
            assert_eq!(terminal.command, expected);
            assert_eq!(terminal.detected.as_deref(), Some("codex"));
            assert!(state.pending_release.contains(&TERM.get()));
        }
        assert_eq!(
            state.observe_event(lookup(Some(&["/bin/bash"]))).panes,
            [(TERM, PaneChange::CommandReleased)]
        );
        let terminal = &state.snapshot().panes.as_ref().unwrap()[0];
        assert!(terminal.detected.is_none());
        assert!(!state.pending_release.contains(&TERM.get()));
        assert!(agents::classify(terminal, &BTreeMap::new()).is_none());

        state.observe_event(command(&["codex"], true));
        state.observe_event(command(&[], false));
        assert!(state
            .observe_event(lookup(Some(&["codex"])))
            .panes
            .is_empty());
        assert!(!state.pending_release.contains(&TERM.get()));
        assert_eq!(
            state.snapshot().panes.as_ref().unwrap()[0]
                .detected
                .as_deref(),
            Some("codex")
        );
    }
}

#[test]
fn hook_only_question_survives_notifications_and_duplicate_reports() {
    let mut state = state();
    let terminal = pane(TERM, "shell", Some("claude"));
    settle(&mut state, vec![terminal.clone()]);
    subscribe(&mut state);
    let text = "Which worktree should I use?";
    let effects = state.observe_event(question("one", text));
    assert_eq!(effects.waiting.len(), 1);
    assert_eq!(effects.waiting[0].pane, TERM);
    assert_eq!(effects.waiting[0].text.lines().nth(1), Some(text));
    let messages = publish(&mut state);
    let snapshot = payload(&messages, AGENT_SNAPSHOT);
    assert_eq!(snapshot["hooks"]["7"]["waiting_on"], text);
    assert_eq!(snapshot["hooks"]["7"]["cwd"], "/work/");
    assert_eq!(snapshot["panes"][0]["cwd"], "/work");
    assert!(snapshot["panes"][0]["last_hook_at_ms"].is_null());
    assert_eq!(payload(&messages, AGENT_COUNTS)["waiting"], 1);

    settle(&mut state, vec![terminal.clone()]);
    assert!(state.observe_event(notification("one")).waiting.is_empty());
    assert!(state.observe_event(notification("one")).waiting.is_empty());
    assert_eq!(
        state.snapshot().hooks[&TERM.get()].waiting_on.as_deref(),
        Some(text)
    );
    assert_eq!(
        state
            .observe_event(question("two", "Which branch?"))
            .waiting
            .len(),
        1
    );
    assert_eq!(
        state.snapshot().hooks[&TERM.get()].waiting_on.as_deref(),
        Some("Which branch?")
    );

    assert!(state
        .observe_event(hook(json!({
            "hook_event_name": "SessionEnd", "session_id": "one"
        })))
        .waiting
        .is_empty());
    assert!(state.snapshot().hooks.contains_key(&TERM.get()));
    state.observe_event(hook(
        json!({"hook_event_name": "SessionEnd", "session_id": "two"}),
    ));
    assert!(state.snapshot().hooks.is_empty());

    let mut focused = terminal;
    focused.focus.is_focused = true;
    settle(&mut state, vec![focused]);
    assert!(state
        .observe_event(question("three", text))
        .waiting
        .is_empty());
    assert!(state
        .observe_event(question("three", text))
        .waiting
        .is_empty());

    let malformed = Observation::Hook(AgentEvent {
        pane_id: TERM,
        raw: "{".into(),
        ..Default::default()
    });
    assert!(state.observe_event(malformed).waiting.is_empty());
    state.observe_event(hook(json!({
        "hook_event_name": "UserPromptSubmit", "session_id": "three", "archive_only": true
    })));
    assert_eq!(
        state.snapshot().hooks[&TERM.get()].phase,
        HookPhase::Waiting
    );
    state.observe_event(hook(json!({
        "hook_event_name": "UserPromptSubmit", "session_id": "three"
    })));
    assert_eq!(state.snapshot().hooks[&TERM.get()].phase, HookPhase::Busy);
    assert!(state.snapshot().hooks[&TERM.get()].waiting_on.is_none());

    settle(&mut state, vec![]);
    assert!(state
        .observe_event(question("missing", text))
        .waiting
        .is_empty());
    assert!(state.snapshot().hooks.is_empty());
}

#[test]
fn matching_session_end_clears_waiting_while_the_terminal_is_hidden() {
    let mut state = state();
    let mut terminal = pane(TERM, "shell", Some("claude"));
    settle(&mut state, vec![terminal.clone()]);
    subscribe(&mut state);
    state.observe_event(question("waiting", "Which branch?"));
    assert_eq!(payload(&publish(&mut state), AGENT_COUNTS)["waiting"], 1);

    terminal.focus.is_suppressed = true;
    settle(&mut state, vec![terminal.clone()]);
    assert_eq!(state.snapshot().suppressed_panes[0].pane_id, TERM.get());
    assert_eq!(payload(&publish(&mut state), AGENT_COUNTS)["waiting"], 0);
    state.observe_event(hook(
        json!({"hook_event_name": "SessionEnd", "session_id": "different"}),
    ));
    assert!(state.snapshot().hooks.contains_key(&TERM.get()));
    state.observe_event(hook(
        json!({"hook_event_name": "SessionEnd", "session_id": "waiting"}),
    ));
    assert!(state.snapshot().hooks.is_empty());

    terminal.focus.is_suppressed = false;
    assert!(settle(&mut state, vec![terminal]).waiting.is_empty());
    let messages = publish(&mut state);
    let snapshot = payload(&messages, AGENT_SNAPSHOT);
    assert_eq!(snapshot["hooks"], json!({}));
    let counts = payload(&messages, AGENT_COUNTS);
    assert_eq!(counts["total"], 1);
    assert_eq!(counts["waiting"], 0);
}

#[test]
fn matching_answer_clears_waiting_while_the_terminal_is_hidden() {
    let mut state = state();
    let mut terminal = pane(TERM, "shell", Some("claude"));
    settle(&mut state, vec![terminal.clone()]);
    subscribe(&mut state);
    state.observe_event(question("waiting", "Which branch?"));
    assert_eq!(payload(&publish(&mut state), AGENT_COUNTS)["waiting"], 1);

    terminal.focus.is_suppressed = true;
    settle(&mut state, vec![terminal.clone()]);
    let answer = |session_id| {
        hook(json!({
            "hook_event_name": "PostToolUse", "tool_name": "AskUserQuestion", "session_id": session_id,
        }))
    };
    state.observe_event(answer("different"));
    assert_eq!(
        state.snapshot().hooks[&TERM.get()].phase,
        HookPhase::Waiting
    );
    assert!(state.observe_event(answer("waiting")).waiting.is_empty());
    let feed = &state.snapshot().hooks[&TERM.get()];
    assert_eq!(feed.phase, HookPhase::Busy);
    assert!(feed.waiting_on.is_none());
    assert!(state.waits.is_empty());

    terminal.focus.is_suppressed = false;
    assert!(settle(&mut state, vec![terminal]).waiting.is_empty());
    let messages = publish(&mut state);
    assert!(payload(&messages, AGENT_SNAPSHOT)["hooks"]["7"]["waiting_on"].is_null());
    let counts = payload(&messages, AGENT_COUNTS);
    assert_eq!(counts["busy"], 1);
    assert_eq!(counts["waiting"], 0);
}

#[test]
fn checkout_recovers_on_hook_session_end() {
    for (pty_update, newer_pty) in [(false, false), (true, false), (true, true)] {
        let mut state = state();
        let mut terminal = pane(TERM, "shell", Some("claude"));
        terminal.process.cwd = Some("/shell".into());
        settle(&mut state, vec![terminal.clone()]);
        subscribe(&mut state);
        if pty_update {
            state.observe_event(Observation::Cwd {
                pane: TERM,
                cwd: "/current/".into(),
            });
            terminal.process.cwd = Some("/current".into());
            assert!(settle(&mut state, vec![terminal.clone()]).panes.is_empty());
        }

        state.observe_event(question("one", "Which checkout?"));
        assert_eq!(
            payload(&publish(&mut state), AGENT_SNAPSHOT)["panes"][0]["cwd"],
            "/work"
        );
        assert!(settle(&mut state, vec![terminal.clone()]).panes.is_empty());
        let duplicate = state.observe_event(question("one", "Which checkout?"));
        assert!(duplicate.panes.is_empty());
        assert!(duplicate.waiting.is_empty());
        assert!(publish(&mut state).is_empty());
        if newer_pty {
            state.observe_event(Observation::Cwd {
                pane: TERM,
                cwd: "/newer/".into(),
            });
            assert!(settle(&mut state, vec![terminal.clone()]).panes.is_empty());
            assert_eq!(
                payload(&publish(&mut state), AGENT_SNAPSHOT)["panes"][0]["cwd"],
                "/newer"
            );
            terminal.process.cwd = Some("/newer".into());
        }
        let effects = state.observe_event(hook(
            json!({"hook_event_name": "SessionEnd", "session_id": "one"}),
        ));
        let cwd = terminal.process.cwd.as_deref().unwrap();
        let mut expected = vec![prompt("one", None)];
        if !newer_pty {
            expected.push((
                TERM,
                PaneChange::Location {
                    tab: Some(TabId::new(10)),
                    checkout: Some(Location::new(None::<&str>, cwd)),
                    bubblewrap: None,
                },
            ));
        }
        assert_eq!(effects.panes, expected);
        let messages = publish(&mut state);
        let snapshot = payload(&messages, AGENT_SNAPSHOT);
        assert_eq!(snapshot["panes"][0]["cwd"], cwd);
        assert!(snapshot["panes"][0]["provider_agent"].is_null());
        assert_eq!(snapshot["hooks"], json!({}));
        assert!(settle(&mut state, vec![terminal.clone()]).panes.is_empty());
        assert!(publish(&mut state).is_empty());
        if pty_update {
            terminal.process.cwd = Some("/shell".into());
            assert!(settle(&mut state, vec![terminal]).panes.is_empty());
            assert!(publish(&mut state).is_empty());
        }
    }
}

#[test]
fn provider_wait_survives_osc_duplicates_and_split_report_until_matching_hook() {
    let mut state = state();
    let mut terminal = pane(TERM, "shell", Some("claude"));
    let mut provider = agents::registered_agent("claude", None);
    provider.source = AgentSource::Reported;
    provider.session_id = Some("live".into());
    provider.state = AgentState::Waiting;
    provider.waiting_on = Some("Accepted provider question".into());
    terminal.process.agent = Some(provider.clone());
    terminal.process.last_hook_at_ms = Some(2500);
    terminal.process.program_status.current = Some(ProgramStatusRecord {
        state: Some(ProgramState::Working),
        msg: Some("OSC detail".into()),
        ..Default::default()
    });
    subscribe(&mut state);
    settle(&mut state, vec![terminal.clone()]);
    publish(&mut state);
    settle(&mut state, vec![terminal.clone()]);
    assert!(publish(&mut state).is_empty());
    assert!(state
        .observe_event(notification("other"))
        .waiting
        .is_empty());

    state.stage_panes(report([(0, vec![terminal.clone()])]));
    assert!(state.observe_event(notification("live")).waiting.is_empty());
    assert!(publish(&mut state).is_empty());
    let effects = state.settle_tabs(&[tab(0, TabId::new(10), true)]);
    assert_eq!(effects.waiting.len(), 1);
    assert_eq!(
        effects.waiting[0].text.lines().nth(1),
        Some("Accepted provider question")
    );
    assert!(state.observe_event(notification("live")).waiting.is_empty());
    assert!(publish(&mut state).is_empty());

    terminal.process.last_hook_at_ms = Some(2600);
    settle(&mut state, vec![terminal.clone()]);
    assert!(state.observe_event(notification("live")).waiting.is_empty());
    let messages = publish(&mut state);
    assert_eq!(messages.len(), 1);
    let snapshot = payload(&messages, AGENT_SNAPSHOT);
    assert_eq!(snapshot["panes"][0]["last_hook_at_ms"], 2600);
    let visible = &state.snapshot().panes.as_ref().unwrap()[0];
    assert_eq!(visible.provider_agent.as_ref(), Some(&provider));
    assert_eq!(visible.agent.as_ref().unwrap().state, AgentState::Busy);
    assert_eq!(
        state.snapshot().hooks[&TERM.get()].waiting_on.as_deref(),
        Some("Accepted provider question")
    );

    terminal.process.program_status.current = None;
    assert!(settle(&mut state, vec![terminal.clone()])
        .waiting
        .is_empty());
    let visible = &state.snapshot().panes.as_ref().unwrap()[0];
    assert_eq!(visible.agent.as_ref(), Some(&provider));
    assert_eq!(visible.last_hook_at_ms, Some(2600));
    assert_eq!(payload(&publish(&mut state), AGENT_COUNTS)["waiting"], 1);

    terminal.process.exited = true;
    settle(&mut state, vec![terminal]);
    assert!(state.snapshot().hooks.is_empty());
}

#[test]
fn same_layer_multiple_client_focus_cannot_suppress_a_wait_for_the_wrong_pane() {
    let mut state = state();
    let mut waiting = pane(TERM, "waiting", Some("claude"));
    waiting.focus.is_focused = true;
    let mut other = pane(TerminalId::new(8), "other", Some("codex"));
    other.focus.is_focused = true;
    settle(&mut state, vec![waiting.clone(), other.clone()]);
    assert_eq!(state.snapshot().focused, None);
    assert_eq!(state.snapshot().last_focused_agent, None);
    assert!(state
        .observe_event(question("wait", "Which tab?"))
        .waiting
        .is_empty());
    assert!(state.waits[&TERM.get()].matched);

    waiting.focus.is_focused = false;
    let effects = settle(&mut state, vec![waiting.clone(), other.clone()]);
    assert_eq!(state.snapshot().focused, Some(8));
    assert_eq!(state.snapshot().last_focused_agent, Some(8));
    assert_eq!(effects.waiting.len(), 1);
    assert_eq!(effects.waiting[0].pane, TERM);
    assert!(settle(&mut state, vec![waiting, other]).waiting.is_empty());
}

#[test]
fn clientless_layout_delivers_an_actionable_wait_before_reattachment() {
    let mut state = state();
    let mut terminal = pane(TERM, "waiting", Some("claude"));
    terminal.focus.is_focused = true;
    let manifest = report([(0, vec![terminal.clone()])]);
    state.stage_panes(manifest.clone());
    state.settle_tabs(&[tab(0, TabId::new(10), false)]);
    assert_eq!(state.snapshot().focused, None);

    let text = "Which worktree should I use?";
    let effects = state.observe_event(question("wait", text));
    assert_eq!(effects.waiting.len(), 1);
    assert_eq!(effects.waiting[0].pane, TERM);
    assert_eq!(effects.waiting[0].text.lines().nth(1), Some(text));
    assert!(state.observe_event(notification("wait")).waiting.is_empty());
    state.stage_panes(manifest);
    assert!(state
        .settle_tabs(&[tab(0, TabId::new(10), false)])
        .waiting
        .is_empty());
    assert!(state
        .observe_event(hook(
            json!({"hook_event_name": "SessionEnd", "session_id": "wait"}),
        ))
        .waiting
        .is_empty());
    assert!(state.snapshot().hooks.is_empty());
    assert!(settle(&mut state, vec![terminal]).waiting.is_empty());
    assert_eq!(state.snapshot().focused, Some(TERM.get()));
}

#[test]
fn a_pane_outside_the_client_focus_candidates_notifies_before_session_end() {
    let mut state = state();
    let terminal = pane(TERM, "waiting", Some("claude"));
    let mut a = pane(TerminalId::new(8), "client A", None);
    a.focus.is_focused = true;
    let mut b = pane(TerminalId::new(9), "client B", None);
    b.focus.is_focused = true;
    settle(&mut state, vec![terminal.clone(), a.clone(), b]);
    assert_eq!(state.snapshot().focused, None);

    let text = "Which worktree should I use?";
    let effects = state.observe_event(question("wait", text));
    assert_eq!(effects.waiting.len(), 1);
    assert_eq!(effects.waiting[0].pane, TERM);
    assert_eq!(effects.waiting[0].text.lines().nth(1), Some(text));
    assert!(state.observe_event(notification("wait")).waiting.is_empty());
    state.observe_event(hook(
        json!({"hook_event_name": "SessionEnd", "session_id": "wait"}),
    ));
    assert!(state.snapshot().hooks.is_empty());
    assert!(settle(&mut state, vec![terminal, a]).waiting.is_empty());
}

pub(crate) fn reading(text: &str, output_age: u64) -> BTreeMap<TerminalId, PaneContents> {
    BTreeMap::from([(
        TERM,
        PaneContents {
            viewport: vec![text.into(), "  ".into()],
            last_output_ms_ago: Some(ElapsedMillis::new(output_age)),
            ..Default::default()
        },
    )])
}

#[test]
fn activity_uses_a_real_baseline_and_only_proposes_against_the_raw_record() {
    let mut state = state();
    let mut pane = pane(TERM, "shell", None);
    let mut provider = agents::registered_agent("claude", None);
    provider.state = AgentState::Idle;
    pane.process.agent = Some(provider.clone());
    pane.process.program_status.current = Some(ProgramStatusRecord {
        state: Some(ProgramState::Blocked),
        ..Default::default()
    });
    settle(&mut state, vec![pane]);
    let mut scrolled = reading("old", 0);
    scrolled.get_mut(&TERM).unwrap().is_scrolled = true;
    for inputs in [&scrolled, &BTreeMap::new()] {
        assert!(state.sample_activity(inputs, INTERVAL).is_empty());
        assert!(state.snapshot().activity.is_empty());
    }

    let mut initial = reading("live", 9000);
    let sample = initial.get_mut(&TERM).unwrap();
    sample.viewport = vec!["live".into()];
    sample.lines_above_viewport = vec!["above".into()];
    sample.lines_below_viewport = vec!["below".into(), " ".into()];
    let proposals = state.sample_activity(&initial, INTERVAL);
    assert!(
        matches!(proposals.as_slice(), [PluginCommand::SetPaneAgentActivity {
        pane_id: PaneId::Terminal(TERM), expected, state: AgentState::Busy,
    }] if expected == &provider)
    );
    let hash = agents::fingerprint("above\nlive\nbelow");
    assert_eq!(state.snapshot().activity[&TERM.get()], (hash, 0));
    assert!(state.sample_activity(&initial, INTERVAL).is_empty());
    assert_eq!(state.snapshot().activity[&TERM.get()], (hash, 1));
    assert!(state
        .sample_activity(&reading("stale reflow", 9001), INTERVAL)
        .is_empty());
    assert_eq!(state.snapshot().activity[&TERM.get()], (hash, 2));
    assert!(state.sample_activity(&scrolled, INTERVAL).is_empty());
    assert!(state.sample_activity(&BTreeMap::new(), INTERVAL).is_empty());
    assert_eq!(state.snapshot().activity[&TERM.get()], (hash, 4));
    assert_eq!(
        state
            .sample_activity(&reading("genuinely changed", 9000), INTERVAL)
            .len(),
        1
    );
    assert_eq!(
        state.snapshot().activity[&TERM.get()],
        (agents::fingerprint("genuinely changed"), 0)
    );
    assert_eq!(
        state.snapshot().panes.as_ref().unwrap()[0]
            .provider_agent
            .as_ref(),
        Some(&provider)
    );
}

#[test]
fn suppression_drops_idle_baseline_and_idle_polls_change_only_the_snapshot() {
    let mut state = state();
    let mut terminal = pane(TERM, "shell", Some("codex"));
    terminal.focus.is_focused = true;
    settle(&mut state, vec![terminal.clone()]);
    subscribe(&mut state);
    let sample = reading("output", 0);
    state.sample_activity(&sample, INTERVAL);
    assert_eq!(payload(&publish(&mut state), AGENT_COUNTS)["busy"], 1);
    state.sample_activity(&sample, INTERVAL);
    assert_eq!(payload(&publish(&mut state), AGENT_COUNTS)["idle"], 1);
    state.sample_activity(&sample, INTERVAL);
    let messages = publish(&mut state);
    assert_eq!(messages.len(), 1);
    assert_eq!(payload(&messages, AGENT_SNAPSHOT)["activity"]["7"][1], 2);

    terminal.focus.is_suppressed = true;
    terminal.focus.is_focused = false;
    let mut editor = pane(TerminalId::new(8), "editor", None);
    editor.focus.is_focused = true;
    settle(&mut state, vec![terminal.clone(), editor.clone()]);
    state.sample_activity(&sample, INTERVAL);
    assert!(state.snapshot().activity.is_empty());
    let messages = publish(&mut state);
    assert_eq!(payload(&messages, AGENT_COUNTS)["total"], 0);
    assert_eq!(
        payload(&messages, AGENT_SNAPSHOT)["last_focused_agent"],
        TERM.get()
    );
    terminal.focus.is_suppressed = false;
    settle(&mut state, vec![terminal, editor.clone()]);
    state.sample_activity(&BTreeMap::new(), INTERVAL);
    assert!(state.snapshot().activity.is_empty());
    let messages = publish(&mut state);
    assert_eq!(
        payload(&messages, AGENT_SNAPSHOT)["last_focused_agent"],
        TERM.get()
    );
    let counts = payload(&messages, AGENT_COUNTS);
    assert_eq!(counts["unknown"], 1);
    assert_eq!(counts["idle"], 0);
    settle(&mut state, vec![editor]);
    assert!(payload(&publish(&mut state), AGENT_SNAPSHOT)["last_focused_agent"].is_null());
}

#[test]
fn accepted_submissions_report_their_uncut_text() {
    let mut state = state();
    settle(&mut state, vec![pane(TERM, "shell", Some("claude"))]);
    let long = "é".repeat(700);
    for (text, expected) in [
        (json!("  Fix the parser \n"), Some("Fix the parser")),
        (json!(long), Some(long.as_str())),
        (
            json!("<pasted_content id=\"1\">\nFix it\n</pasted_content id=\"1\">"),
            Some("Fix it"),
        ),
        (json!(" \n "), None),
        (Value::Null, None),
    ] {
        assert_eq!(
            state.observe_event(submission("one", text)).panes,
            [prompt("one", expected)]
        );
    }

    settle(&mut state, vec![reported("one")]);
    assert!(state
        .observe_event(submission("other", json!("Not this pane's conversation")))
        .panes
        .is_empty());
    for name in ["UserPromptSubmit", "SessionEnd"] {
        let archived = hook(json!({
            "hook_event_name": name, "session_id": "one", "prompt": "Old", "archive_only": true,
        }));
        assert!(state.observe_event(archived).panes.is_empty());
    }
}

#[test]
fn a_session_end_clears_the_prompt_after_the_pane_report_cleared_the_feed() {
    let mut state = state();
    settle(&mut state, vec![reported("one")]);
    let submitted = state.observe_event(submission("one", json!("Fix the parser")));
    assert_eq!(submitted.panes, [prompt("one", Some("Fix the parser"))]);

    // The host publishes the pane without its agent before it sends the event.
    let effects = settle(&mut state, vec![pane(TERM, "shell", Some("claude"))]);
    assert!(state.snapshot().hooks.is_empty());
    assert!(effects.panes.is_empty());
    let effects = state.observe_event(session_end("one"));
    assert_eq!(effects.panes, [prompt("one", None)]);
}

#[test]
fn a_session_end_for_another_conversation_clears_the_prompt_and_keeps_the_feed() {
    let mut state = state();
    settle(&mut state, vec![reported("one")]);
    assert_eq!(
        state.observe_event(session_end("other")).panes,
        [prompt("other", None)]
    );
    assert_eq!(state.snapshot().hooks[&TERM.get()].session_id, "one");
    assert_eq!(
        state.observe_event(session_end("one")).panes,
        [prompt("one", None)]
    );
    assert!(state.snapshot().hooks.is_empty());
}

#[test]
fn prompts_queued_while_settling_arrive_once_and_in_order() {
    let mut state = state();
    let mut terminal = reported("one");
    terminal.process.exited = true;
    settle(&mut state, vec![terminal]);

    state.stage_panes(report([(0, vec![reported("two")])]));
    for event in [submission("two", json!("Next task")), session_end("two")] {
        assert!(state.observe_event(event).panes.is_empty());
    }
    let effects = state.settle_tabs(&[tab(0, TabId::new(10), true)]);
    assert_eq!(
        effects.panes,
        [
            (TERM, PaneChange::Replaced),
            prompt("two", Some("Next task")),
            prompt("two", None),
        ]
    );
    let again = settle(&mut state, vec![reported("two")]);
    assert!(again.panes.is_empty());

    // A pane missing from the staged report is forgotten when that report settles.
    state.stage_panes(report([(0, vec![])]));
    assert!(state.observe_event(session_end("two")).panes.is_empty());
    let effects = state.settle_tabs(&[tab(0, TabId::new(10), true)]);
    assert_eq!(effects.panes, [(TERM, PaneChange::Closed)]);
}
