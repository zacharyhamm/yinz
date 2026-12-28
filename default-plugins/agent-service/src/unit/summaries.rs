use super::*;
use crate::observe::tests::{command, hook, question, reading, reported, session_end, submission};
use crate::state::tests::{pane, report, settle, state, tab, Script, FIRST, TERM};
use crate::Observation;
use agent_proto::{location::Location, projects::Repository};
use serde_json::{json, Value};

const TICK: ElapsedMillis = ElapsedMillis::new(5000);
const SCREEN: &str = "All forty-two parser tests pass and the branch is ready for review.";
const REPLY: &str = "The parser is fixed and its tests pass.";

/// The state, its summaries and everything the caller supplies, kept in step the way the service
/// will: every state call hands its effects to the summaries.
struct World {
    state: State,
    summaries: Summaries,
    repositories: Probed,
    config: BTreeMap<String, String>,
    env: BTreeMap<String, String>,
    screen: Option<PaneContents>,
    now_ms: i64,
}

impl World {
    fn new(panes: Vec<PaneInfo>) -> Self {
        let mut world = Self {
            state: state(),
            summaries: Summaries::default(),
            repositories: Probed::default(),
            config: BTreeMap::new(),
            env: BTreeMap::from([("OPENAI_API_KEY".into(), "key".into())]),
            screen: None,
            now_ms: 100,
        };
        world.settle(panes);
        world
    }

    fn settle(&mut self, panes: Vec<PaneInfo>) {
        let effects = settle(&mut self.state, panes);
        self.summaries.apply(&self.state, &effects);
    }

    fn observe(&mut self, event: Observation) {
        let effects = self.state.observe_event(event);
        self.summaries.apply(&self.state, &effects);
    }

    fn tick(&mut self) {
        self.summaries.tick(&self.state, TICK);
    }

    fn input(&self) -> SummaryInput<'_> {
        SummaryInput {
            state: &self.state,
            repositories: &self.repositories,
            config: &self.config,
            env: &self.env,
            now_ms: self.now_ms,
        }
    }

    fn pane(&mut self, run: Option<&mut AgentRun>) -> Vec<PluginCommand> {
        let screen = self.screen.clone();
        let mut host = Script::new(|command: &PluginCommand| {
            assert_eq!(
                *command,
                PluginCommand::GetPaneScrollback {
                    pane_id: PaneId::Terminal(TERM),
                    get_full_scrollback: false,
                }
            );
            Ok(TypedReply::Scrollback(screen.clone()))
        });
        let mut summaries = std::mem::take(&mut self.summaries);
        let commands = summaries.summarize_pane(self.input(), &mut host, TERM, run);
        self.summaries = summaries;
        commands
    }

    fn run(&mut self, run: &mut AgentRun) -> Vec<PluginCommand> {
        let mut summaries = std::mem::take(&mut self.summaries);
        let commands = summaries.summarize_run(self.input(), run);
        self.summaries = summaries;
        commands
    }

    fn finish(
        &mut self,
        status: u16,
        body: &[u8],
        context: &BTreeMap<String, String>,
        run: Option<&mut AgentRun>,
    ) -> Vec<PluginCommand> {
        self.summaries
            .finish(&self.state, status, body, context, run, self.now_ms)
    }

    fn accepted(&self) -> Option<Summary> {
        self.summaries.by_pane().remove(&TERM.get())
    }
}

fn claude() -> PaneInfo {
    let mut pane = pane(TERM, "shell", Some("claude"));
    pane.process.cwd = Some("/work".into());
    pane
}

/// A Claude pane in `/work` that reported conversation `one`.
fn hooked() -> World {
    let mut pane = reported("one");
    pane.process.cwd = Some("/work".into());
    World::new(vec![pane])
}

fn run(entries: &[(&str, &str)]) -> AgentRun {
    let entries: Vec<_> = entries
        .iter()
        .zip(1..)
        .map(|((kind, text), revision)| json!({"revision": revision, "kind": kind, "text": text}))
        .collect();
    serde_json::from_value(json!({
        "id": "run-1", "pane_id": 7, "kind": "claude", "cwd": "/archived", "started_at_ms": 1,
        "revision": entries.len(), "entries": entries,
    }))
    .unwrap()
}

fn worked() -> AgentRun {
    run(&[("prompt", "Old request"), ("message", "Working on it")])
}

/// The context of the one request in `commands`, and the text it gives the model.
fn sent(commands: &[PluginCommand]) -> (BTreeMap<String, String>, String) {
    let [PluginCommand::WebRequest(_, HttpVerb::Post, _, body, context, None, None)] = commands
    else {
        panic!("expected one web request, got {commands:?}");
    };
    let body: Value = serde_json::from_slice(body).unwrap();
    let text = body["messages"][1]["content"].as_str().unwrap().to_owned();
    (context.clone(), text)
}

/// The user's request quoted in a model prompt, if it has that section.
fn asked(text: &str) -> Option<&str> {
    let (_, rest) = text.split_once("\n\n--- the user asked ---\n")?;
    Some(rest.split_once("\n\n--- run history ---\n").unwrap().0)
}

fn reply(text: &str, title: &str, awaiting: bool) -> Vec<u8> {
    let summary = json!({"summary": text, "title": title, "awaiting": awaiting}).to_string();
    json!({"choices": [{"message": {"content": summary}}]})
        .to_string()
        .into_bytes()
}

fn toasts(commands: &[PluginCommand]) -> Vec<&str> {
    commands
        .iter()
        .filter_map(|command| match command {
            PluginCommand::Notify(text, Some(PaneId::Terminal(TERM)), None) => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

fn titles(commands: &[PluginCommand]) -> Vec<&str> {
    commands
        .iter()
        .filter_map(|command| match command {
            PluginCommand::RenameTerminalPane(TERM, title) => Some(title.as_str()),
            _ => None,
        })
        .collect()
}

#[test]
fn the_branch_is_the_one_checked_out_where_the_pane_works() {
    let checkout = |branch: Option<&str>| Repository {
        branch: branch.map(str::to_owned),
        common_dir: Some("/work/.git".into()),
        ..Repository::folder("/work")
    };
    for (repository, expected) in [
        (
            Some(checkout(Some("topic"))),
            "Agent: claude. Folder: /work. Branch: topic.",
        ),
        (Some(checkout(None)), "Agent: claude. Folder: /work."),
        (
            Some(Repository::folder("/work")),
            "Agent: claude. Folder: /work.",
        ),
        (None, "Agent: claude. Folder: /work."),
    ] {
        let mut other = pane(TerminalId::new(8), "other", Some("claude"));
        other.process.cwd = Some("/other".into());
        for with_feed in [true, false] {
            let mut world = World::new(vec![claude(), other.clone()]);
            world.repositories = repository
                .clone()
                .map(|repository| (Location::local("/work"), repository))
                .into_iter()
                .chain([(Location::local("/other"), checkout(Some("decoy")))])
                .collect();
            if with_feed {
                world.observe(submission("one", json!("Fix the parser")));
            } else {
                world.screen = reading(SCREEN, 0).remove(&TERM);
                world.state.sample_activity(&reading(SCREEN, 0), TICK);
            }
            let (_, text) = sent(&world.pane(Some(&mut worked())));
            assert_eq!(text.lines().next(), Some(expected));
        }
    }
}

#[test]
fn a_reporting_agent_is_described_by_its_own_run() {
    let mut world = hooked();
    assert!(world.pane(None).is_empty());
    assert!(world.pane(Some(&mut run(&[("step", "ls")]))).is_empty());
    let mut run = run(&[
        (
            "prompt",
            "<system-reminder>\nbe brief\n</system-reminder>\nFix it",
        ),
        ("tool_call", "ls"),
        ("plan", "Read the parser"),
        ("question", "Which parser?"),
        ("message", "The second one"),
        ("summary", "An earlier summary"),
        ("result", "Fixed"),
    ]);
    let (context, text) = sent(&world.pane(Some(&mut run)));
    let history = "prompt: Fix it\nplan: Read the parser\nquestion: Which parser?\n\
                   message: The second one\nresult: Fixed";
    assert_eq!(text.split_once("--- run history ---\n").unwrap().1, history);
    assert_eq!(context["summary_pane"], "7");
    assert_eq!(
        world.summaries.target(&context),
        Some(SummaryTarget::Pane(TERM))
    );
    // One request at a time.
    assert!(world.pane(Some(&mut run)).is_empty());
}

#[test]
fn a_silent_agent_is_described_by_a_screen_its_process_wrote() {
    let changed = "The process printed something else that is long enough to summarize.";
    for (baseline, shown, age, scrolled, expected) in [
        (Some(SCREEN), Some(SCREEN), 60_000, false, true),
        (Some(SCREEN), Some(changed), 7_500, false, true),
        (Some(SCREEN), Some(changed), 7_501, false, false),
        (Some(SCREEN), Some(SCREEN), 0, true, false),
        (Some("short"), Some("short"), 0, false, false),
        (None, Some(SCREEN), 0, false, false),
        (Some(SCREEN), None, 0, false, false),
    ] {
        let mut world = World::new(vec![claude()]);
        if let Some(baseline) = baseline {
            world.state.sample_activity(&reading(baseline, 0), TICK);
        }
        world.screen = shown.map(|text| PaneContents {
            is_scrolled: scrolled,
            ..reading(text, age).remove(&TERM).unwrap()
        });
        let commands = world.pane(None);
        assert_eq!(!commands.is_empty(), expected, "{shown:?} {age} {scrolled}");
        if expected {
            let (context, text) = sent(&commands);
            assert_eq!(text.split_once("--- pane ---\n").unwrap().1, shown.unwrap());
            world.finish(200, &reply(REPLY, "", false), &context, None);
            // The summary is about the screen the baseline was taken from.
            assert_eq!(
                world.accepted().unwrap().hash,
                agents::fingerprint(baseline.unwrap())
            );
        }
        world.env.clear();
        assert!(world.pane(None).is_empty());
    }
}

#[test]
fn an_inferred_wait_is_visible_in_the_summary_without_interrupting_the_user() {
    for awaiting in [false, true] {
        let mut pane = claude();
        pane.focus.is_focused = false;
        let mut world = World::new(vec![pane]);
        world.state.sample_activity(&reading(SCREEN, 0), TICK);
        world.screen = reading(SCREEN, 0).remove(&TERM);
        let (context, _) = sent(&world.pane(None));
        let commands = world.finish(200, &reply(REPLY, "", awaiting), &context, None);
        assert_eq!(world.accepted().unwrap().awaiting, awaiting);
        assert_eq!(toasts(&commands).len(), usize::from(!awaiting));
    }
}

#[test]
fn without_an_endpoint_the_latest_message_is_the_summary_unless_disabled() {
    let mut world = hooked();
    world.env.clear();
    let mut short = run(&[("message", "Done")]);
    assert!(world.pane(Some(&mut short)).is_empty());
    assert!(world.accepted().is_none());

    let older = "An older message that is long enough to have been summarized.";
    let source = run(&[("message", older), ("result", SCREEN), ("prompt", "Next")]);
    for archived in [false, true] {
        world.config = BTreeMap::from([("summaries".into(), "false".into())]);
        let mut run = source.clone();
        for endpoint in [false, true] {
            if endpoint {
                world.env.insert("OPENAI_API_KEY".into(), "key".into());
            }
            let commands = if archived {
                world.run(&mut run)
            } else {
                world.pane(Some(&mut run))
            };
            assert!(commands.is_empty());
            assert_eq!(run, source);
        }
        world.env.clear();
        world.config.clear();
        let commands = if archived {
            world.run(&mut run)
        } else {
            world.pane(Some(&mut run))
        };
        assert_eq!(toasts(&commands).len(), usize::from(!archived));
        assert!(titles(&commands).is_empty());
        let summary = run.summary.as_ref().unwrap();
        assert_eq!(summary.text, SCREEN);
        assert_eq!(summary.created_at_ms, Some(100));
        assert_eq!(run.entries.last().unwrap().kind, RunEntryKind::Summary);
        assert_eq!((run.revision, run.summarized_revision), (4, 4));
    }
    assert_eq!(world.accepted().unwrap().text, SCREEN);
}

#[test]
fn a_live_summary_quotes_the_prompt_kept_for_the_pane() {
    let long = "é".repeat(601);
    let task = "<task-notification>\n<task-id>a1</task-id>\n<status>completed</status>\n\
                <summary>Agent finished the audit</summary>\n</task-notification>";
    let task_question = envelope::question(task);
    assert!(!task_question.is_empty() && !task_question.contains('<'));
    for (submitted, expected) in [
        (json!("  Fix the parser \n"), Some("Fix the parser")),
        (json!(long), Some(&long[..1200])),
        (json!(task), Some(task_question.trim())),
        (
            json!("<system-reminder>\nbe brief\n</system-reminder>"),
            None,
        ),
        (json!(" \n "), None),
        (Value::Null, None),
    ] {
        let mut world = hooked();
        // Only accepted submissions count, however many prompts the run holds.
        assert_eq!(asked(&sent(&world.pane(Some(&mut worked()))).1), None);
        world.summaries.pane_requests.clear();
        world.observe(submission("one", json!("An earlier request")));
        world.observe(submission("one", submitted.clone()));
        let (_, text) = sent(&world.pane(Some(&mut worked())));
        assert_eq!(asked(&text), expected, "{submitted}");
        assert!(text.contains("prompt: Old request"));
    }
}

#[test]
fn an_archived_summary_quotes_the_newest_prompt_of_its_run() {
    let long = "é".repeat(601);
    for (newest, expected) in [
        (long.as_str(), Some(&long[..1200])),
        ("<system-reminder>\nbe brief\n</system-reminder>", None),
    ] {
        let mut world = World::new(Vec::new());
        world.repositories.insert(
            Location::local("/archived"),
            Repository {
                branch: Some("today".into()),
                ..Repository::folder("/archived")
            },
        );
        let mut run = run(&[("prompt", "First"), ("prompt", newest), ("result", "Done")]);
        let (context, text) = sent(&world.run(&mut run));
        assert_eq!(asked(&text), expected);
        // The folder may have changed branches since the run ended.
        assert_eq!(
            text.lines().next(),
            Some("Agent: claude. Folder: /archived.")
        );
        assert_eq!(
            world.summaries.target(&context),
            Some(SummaryTarget::Run("run-1".into()))
        );
    }
}

#[test]
fn a_resumed_conversation_starts_without_the_prompt_that_ended_with_it() {
    let mut world = hooked();
    world.observe(submission("one", json!("Fix the parser")));
    let mut run = worked();
    let (context, text) = sent(&world.pane(Some(&mut run)));
    assert_eq!(asked(&text), Some("Fix the parser"));
    world.finish(200, &reply(REPLY, "", false), &context, Some(&mut run));

    // The host reports the pane without its agent before the event that ended it, and nothing
    // confirms the shell, so the command is never released.
    world.settle(vec![pane(TERM, "shell", Some("claude"))]);
    assert!(world.state.snapshot().hooks.is_empty());
    world.observe(session_end("one"));
    world.observe(command(&["/bin/bash"], false));
    world.observe(command(&["claude", "--resume"], true));
    world.settle(vec![reported("one")]);

    let mut resumed = worked();
    resumed.entries.extend(run.entries.iter().skip(2).cloned());
    let (_, text) = sent(&world.pane(Some(&mut resumed)));
    assert_eq!(asked(&text), None);
    assert!(text.contains("prompt: Old request"));
}

#[test]
fn a_pane_hidden_across_a_timer_tick_starts_over_in_the_same_conversation() {
    for (ticks, kept) in [(0, true), (1, false)] {
        let mut world = hooked();
        world.observe(submission("one", json!("Fix the parser")));
        let mut run = worked();
        let (context, _) = sent(&world.pane(Some(&mut run)));
        world.finish(200, &reply(REPLY, "", false), &context, Some(&mut run));
        let (context, _) = sent(&world.pane(Some(&mut run)));

        let mut hidden = reported("one");
        hidden.focus.is_suppressed = true;
        world.settle(vec![hidden]);
        for _ in 0..ticks {
            world.tick();
        }
        world.settle(vec![reported("one")]);
        assert_eq!(world.state.snapshot().hooks[&TERM.get()].session_id, "one");
        assert_eq!(world.accepted().is_some(), kept);
        assert_eq!(world.summaries.target(&context).is_some(), kept);

        world.finish(503, b"", &context, Some(&mut run));
        let (_, text) = sent(&world.pane(Some(&mut run)));
        assert_eq!(asked(&text), kept.then_some("Fix the parser"));
    }

    // A pane its stack still lists stays known.
    let mut world = hooked();
    world.observe(submission("one", json!("Fix the parser")));
    let mut listed = reported("one");
    listed.focus.is_suppressed = true;
    listed.focus.is_stack_list_member = true;
    world.settle(vec![listed]);
    world.tick();
    let (_, text) = sent(&world.pane(Some(&mut worked())));
    assert_eq!(asked(&text), Some("Fix the parser"));
}

#[test]
fn the_first_prompt_of_a_restarted_agent_outlives_the_old_summary() {
    // Until the pane reports a session ID the hook identifies the conversation.
    let mut world = World::new(vec![claude()]);
    world.observe(submission("one", json!("Fix the parser")));
    let mut run = worked();
    let (context, _) = sent(&world.pane(Some(&mut run)));
    world.finish(200, &reply(REPLY, "", false), &context, Some(&mut run));
    assert!(world.accepted().is_some());

    // The first hook from the replacement can be the submission itself.
    world.observe(submission("two", json!("Review the tests")));
    world.settle(vec![reported("two")]);
    assert!(world.accepted().is_none());
    let (_, text) = sent(&world.pane(Some(&mut worked())));
    assert_eq!(asked(&text), Some("Review the tests"));
}

#[test]
fn another_conversation_drops_the_prompt_summary_and_request() {
    let mut world = hooked();
    world.observe(submission("one", json!("Fix the parser")));
    let mut run = worked();
    let (context, _) = sent(&world.pane(Some(&mut run)));
    world.finish(200, &reply(REPLY, "", false), &context, Some(&mut run));
    let (old, _) = sent(&world.pane(Some(&mut run)));

    world.settle(vec![reported("two")]);
    assert!(world.accepted().is_none());
    assert_eq!(world.summaries.target(&old), None);
    let before = run.clone();
    assert!(world
        .finish(200, &reply("Late", "Late", false), &old, Some(&mut run))
        .is_empty());
    assert_eq!(run, before);
    let (_, text) = sent(&world.pane(Some(&mut worked())));
    assert_eq!(asked(&text), None);
}

#[test]
fn a_reply_between_conversations_stays_with_the_one_that_ended() {
    for (next, kept) in [("two", false), ("one", true)] {
        let mut world = hooked();
        let mut run = worked();
        let (context, _) = sent(&world.pane(Some(&mut run)));

        // The conversation ends while the agent command stays, so the pane has no feed.
        world.settle(vec![pane(TERM, "shell", Some("claude"))]);
        world.observe(session_end("one"));
        assert!(world.state.snapshot().hooks.is_empty());
        world.finish(200, &reply(REPLY, "", false), &context, Some(&mut run));
        assert_eq!(world.accepted().unwrap().text, REPLY);
        assert_eq!(run.summary.as_ref().unwrap().text, REPLY);

        world.settle(vec![reported(next)]);
        assert_eq!(world.state.snapshot().hooks[&TERM.get()].session_id, next);
        assert_eq!(world.accepted().is_some(), kept, "{next}");
    }
}

#[test]
fn rejected_replies_change_neither_the_pane_nor_the_run() {
    let good = reply(REPLY, "Parser", false);
    let empty = reply("", "Parser", false);
    for archived in [false, true] {
        for (status, body) in [
            (503, good.as_slice()),
            (199, &good),
            (200, b"not json"),
            (200, &empty),
        ] {
            let mut world = hooked();
            let mut run = worked();
            let commands = if archived {
                world.run(&mut run)
            } else {
                world.pane(Some(&mut run))
            };
            let (context, _) = sent(&commands);
            let mut stale = context.clone();
            stale.insert("summary_id".into(), "99".into());
            assert!(world.finish(200, &good, &stale, Some(&mut run)).is_empty());
            assert!(world.summaries.target(&context).is_some());
            assert!(world
                .finish(status, body, &context, Some(&mut run))
                .is_empty());
            // The failed reply took the request with it.
            assert!(world
                .finish(200, &good, &context, Some(&mut run))
                .is_empty());
            assert_eq!(run, worked());
            assert!(world.accepted().is_none());
        }

        let mut world = hooked();
        let mut requested = worked();
        let commands = if archived {
            world.run(&mut requested)
        } else {
            world.pane(Some(&mut requested))
        };
        let (context, _) = sent(&commands);
        let mut other = AgentRun {
            id: "run-2".into(),
            ..worked()
        };
        let before = other.clone();
        assert!(world
            .finish(200, &good, &context, Some(&mut other))
            .is_empty());
        assert_eq!(other, before);
        assert!(world.accepted().is_none());
    }
}

#[test]
fn replacement_release_and_close_cancel_the_request() {
    let mut exited = claude();
    exited.process.exited = true;
    let good = reply(REPLY, "Parser", false);
    for case in [
        "replaced",
        "pending release",
        "released",
        "exited",
        "closed",
    ] {
        let mut world = World::new(vec![claude()]);
        world.observe(submission("one", json!("Fix the parser")));
        let mut run = worked();
        let (context, _) = sent(&world.pane(Some(&mut run)));
        match case {
            "replaced" => {
                // The same pane ID, running another agent that was launched in its place.
                let mut pane = claude();
                pane.process.terminal_command = Some("claude --resume".into());
                world.settle(vec![pane]);
            },
            "exited" => world.settle(vec![exited.clone()]),
            "closed" => world.settle(Vec::new()),
            _ => {
                world.observe(command(&["/bin/bash"], false));
                if case == "released" {
                    world.observe(Observation::CommandLookup {
                        pane: TERM,
                        argv: Some(vec!["/bin/bash".into()]),
                    });
                }
            },
        }
        let commands = world.finish(200, &good, &context, Some(&mut run));
        assert!(commands.is_empty(), "{case}: {commands:?}");
        assert_eq!(run, worked(), "{case}");
        assert!(world.accepted().is_none(), "{case}");
    }
}

#[test]
fn requests_expire_at_the_thirteenth_tick_even_while_settling() {
    let good = reply(REPLY, "", false);
    for settling in [false, true] {
        let mut world = hooked();
        let mut live = worked();
        let mut archived = AgentRun {
            id: "run-2".into(),
            ..worked()
        };
        let contexts = [
            sent(&world.pane(Some(&mut live))).0,
            sent(&world.run(&mut archived)).0,
        ];
        assert!(world.run(&mut archived).is_empty());
        if settling {
            world.state.stage_panes(report([(0, vec![])]));
        }
        for _ in 0..12 {
            world.tick();
        }
        for context in &contexts {
            assert!(world.summaries.target(context).is_some());
        }
        world.tick();
        for context in &contexts {
            assert!(world.summaries.target(context).is_none());
            assert!(world
                .finish(200, &good, context, Some(&mut live))
                .is_empty());
        }
        assert_eq!(live, worked());
        if !settling {
            sent(&world.pane(Some(&mut live)));
            sent(&world.run(&mut archived));
        }
    }
}

#[test]
fn a_settling_report_prunes_only_once_it_is_complete() {
    let mut world = hooked();
    world.observe(submission("one", json!("Fix the parser")));
    let mut run = worked();
    let (context, _) = sent(&world.pane(Some(&mut run)));
    world.finish(200, &reply(REPLY, "", false), &context, Some(&mut run));
    world.state.stage_panes(report([(0, vec![])]));
    world.tick();
    assert!(world.accepted().is_some());
    let effects = world.state.settle_tabs(&[tab(0, FIRST, true)]);
    world.summaries.apply(&world.state, &effects);
    assert!(world.accepted().is_none());
    assert!(world.summaries.prompts.is_empty());
}

#[test]
fn an_accepted_reply_updates_the_pane_its_title_and_its_run_once() {
    let mut world = hooked();
    let mut run = worked();
    let text = reply(REPLY, "Parser fix", false);
    let (context, _) = sent(&world.pane(Some(&mut run)));
    let commands = world.finish(200, &text, &context, Some(&mut run));
    assert_eq!(commands.len(), 2);
    assert_eq!(titles(&commands), ["Parser fix"]);
    assert_eq!(
        toasts(&commands),
        [format!("agent idle · 7 · claude◆\n{REPLY}")]
    );
    assert_eq!(world.accepted(), run.summary);
    assert_eq!(world.accepted().unwrap().created_at_ms, Some(100));
    let entry = run.entries.last().unwrap();
    assert_eq!(
        (entry.kind, entry.text.as_str()),
        (RunEntryKind::Summary, REPLY)
    );
    assert_eq!((run.revision, run.summarized_revision), (3, 3));
    let once = run.clone();
    assert!(world
        .finish(200, &text, &context, Some(&mut run))
        .is_empty());
    assert_eq!(run, once);

    world.now_ms = 900;
    let (context, _) = sent(&world.pane(Some(&mut run)));
    world.finish(200, &text, &context, Some(&mut run));
    assert_eq!(run, once);
    assert_eq!(world.accepted().unwrap().created_at_ms, Some(100));

    // A run nobody supplied is not an error: the pane summary is still worth showing.
    let (context, _) = sent(&world.pane(Some(&mut run)));
    world.finish(200, &reply("Newer.", "", false), &context, None);
    assert_eq!(world.accepted().unwrap().text, "Newer.");
    assert_eq!(run, once);
}

#[test]
fn an_archived_reply_updates_only_its_run() {
    let mut world = World::new(Vec::new());
    let mut run = worked();
    let text = reply(REPLY, "Parser fix", false);
    for now_ms in [100, 900] {
        world.now_ms = now_ms;
        let (context, _) = sent(&world.run(&mut run));
        assert!(world
            .finish(200, &text, &context, Some(&mut run))
            .is_empty());
        assert_eq!(run.summary.as_ref().unwrap().created_at_ms, Some(100));
        assert_eq!((run.revision, run.summarized_revision), (3, 3));
        assert_eq!(run.entries.len(), 3);
    }
    assert!(world.summaries.by_pane().is_empty());
}

#[test]
fn titles_and_toasts_respect_the_user_and_the_agents_own_report() {
    let body = |awaiting| reply(REPLY, "Parser fix", awaiting);
    // Focus and a wait the agent reported both silence the toast of a model summary.
    for (focused, waiting, guess, toast) in [
        (false, false, true, true),
        (false, true, false, false),
        (true, false, false, false),
    ] {
        let mut pane = claude();
        pane.focus.is_focused = focused;
        let mut world = World::new(vec![pane]);
        if waiting {
            world.observe(question("one", "Continue?"));
        } else {
            world.observe(hook(
                json!({"hook_event_name": "Stop", "session_id": "one"}),
            ));
        }
        let (context, _) = sent(&world.pane(Some(&mut worked())));
        let commands = world.finish(200, &body(guess), &context, None);
        assert_eq!(toasts(&commands).len(), usize::from(toast));
        assert_eq!(titles(&commands), ["Parser fix"]);
        assert_eq!(world.accepted().unwrap().awaiting, waiting);
    }

    // A pane recognized by its title alone was named by its user or its program.
    let mut world = World::new(vec![pane(TERM, "claude", Some("node"))]);
    world.screen = reading(SCREEN, 0).remove(&TERM);
    world.state.sample_activity(&reading(SCREEN, 0), TICK);
    let (context, _) = sent(&world.pane(None));
    let commands = world.finish(200, &body(true), &context, None);
    assert!(commands.is_empty(), "{commands:?}");
    assert!(world.accepted().unwrap().awaiting);
}
