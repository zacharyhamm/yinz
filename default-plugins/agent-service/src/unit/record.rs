use super::super::tests::*;
use super::*;
use crate::state::tests::pane;
use serde_json::{json, Value};

const SECOND: &str = "claude:z";

/// A server whose pane 7 is confirmed on X, with nothing unsaved.
fn on_x(db: &Db) -> Server<'_> {
    db.save(&stored_run("x", 7));
    let (server, commands) = Server::started(db, vec![agent(7, "x"), shell(9)]);
    assert_eq!(commands, [set(7, X)]);
    server
}

/// What a late event must not change.
fn placement(server: &Server) -> impl PartialEq + use<> {
    let runs = &server.runs;
    (
        runs.bindings.clone(),
        runs.last_runs.clone(),
        runs.unseen.clone(),
    )
}

fn whole() -> String {
    "part0 part1 part2 ".to_owned()
}

fn cut(text: &str) -> String {
    format!("{text}{INCOMPLETE}")
}

#[test]
fn events_wait_for_the_owner_and_a_settled_view() {
    let db = Db::new();
    let mut server = Server::new(&db, "h1", "main");
    assert_eq!(server.hook(7, start("x", "startup")), []);
    assert_eq!(server.hook(7, prompt("x", "first")), []);
    assert!(server.runs.held.is_empty());
    assert_eq!(server.update(vec![agent(7, "x")]), [set(7, X)]);
    let held = server.held(X);
    assert_eq!(words(&held.run), ["first"]);
    assert_eq!(held.run.owner(), *server.state.owner());
    assert_eq!((held.run.pane_id, held.run.started_at_ms), (7, 50));
    assert_eq!(server.outcome(X), (RunOutcome::Active, Some(Pending::Edit)));

    server.stage(vec![agent(7, "x")]);
    assert_eq!(server.hook(7, prompt("x", "second")), []);
    assert_eq!(words(&server.held(X).run), ["first"]);
    assert_eq!(server.unstage(), []);
    assert_eq!(words(&server.held(X).run), ["first", "second"]);
    assert!(server.runs.queued.is_empty());
}

#[test]
fn event_moves_its_pane_to_the_run_of_its_conversation() {
    let db = Db::new();
    let mut server = on_x(&db);
    // The record names Y first. Only the event shows that there is a run to create.
    assert_eq!(server.update(vec![agent(7, "y"), shell(9)]), []);
    assert_eq!(server.bound(), [(7, X)]);
    let mut first = prompt("y", "hello");
    first["cwd"] = json!("/work");
    assert_eq!(server.hook(7, first), [(7, None), set(7, Y)]);
    assert_eq!(server.bound(), [(7, Y)]);
    assert_eq!(
        server.outcome(X),
        (RunOutcome::Replaced, Some(Pending::Edit))
    );
    assert_eq!(server.held(Y).run.cwd.as_deref(), Some("/work"));
    assert_eq!(server.outcome(Y), (RunOutcome::Active, Some(Pending::Edit)));
    // The id is published once.
    assert_eq!(server.hook(7, prompt("y", "again")), []);

    assert_eq!(server.hook(7, end("y", &[])), [(7, None)]);
    assert_eq!(
        server.outcome(Y),
        (RunOutcome::Completed, Some(Pending::Edit))
    );
    assert_eq!(server.bound(), []);
    server.persist().unwrap();
    assert_eq!(db.header(Y).outcome, RunOutcome::Completed);
    assert!(server.runs.held.is_empty());

    // The stored conversation is resumed under its own id, also if another server had it.
    for stored in [db.header(Y), owned_by(db.header(Y), "h2", "other")] {
        db.save(&stored);
        assert_eq!(server.hook(7, start("y", "resume")), [set(7, Y)]);
        assert_eq!(server.outcome(Y), ADOPTED);
        assert_eq!(server.held(Y).run.owner(), *server.state.owner());
        server.hook(7, end("y", &[]));
        server.persist().unwrap();
        assert_eq!(db.texts(Y).len(), 2);
    }
}

#[test]
fn run_without_a_session_takes_the_one_its_agent_reports_later() {
    let db = Db::new();
    let (mut server, _) = Server::started(&db, vec![record(7, json!({}))]);
    let commands = server.hook(7, prompt("", "first"));
    let [(7, Some(run))] = &commands[..] else {
        panic!("{commands:?}");
    };
    assert_eq!(server.hook(7, prompt("x", "second")), []);
    assert_eq!(server.bound(), [(7, run.as_str())]);
    assert_eq!(server.held(run).run.session_id, "x");
    assert_eq!(words(&server.held(run).run), ["first", "second"]);
}

#[test]
fn late_event_only_adds_entries_to_its_own_run() {
    let stop = event(
        "Stop",
        "x",
        json!({"prompt_id": "p", "last_assistant_message": "late", "model": "stale"}),
    );
    for is_gone in [false, true] {
        for owner in [Some(("h1", "main")), Some(("h2", "other")), None] {
            for (late, is_end) in [(stop.clone(), false), (end("x", &["late"]), true)] {
                let db = Db::new();
                if let Some((host, name)) = owner {
                    let mut run = owned_by(stored_run("x", 7), host, name);
                    run.outcome = RunOutcome::Closed;
                    run.ended_at_ms = Some(3);
                    db.save(&run);
                }
                db.save(&stored_run("y", 9));
                let panes = if is_gone {
                    vec![agent(9, "y")]
                } else {
                    vec![agent(7, "z"), agent(9, "y")]
                };
                let (mut server, _) = Server::started(&db, panes);
                if !is_gone {
                    assert_eq!(server.hook(7, start("z", "startup")), [set(7, SECOND)]);
                }
                server.persist().unwrap();
                let before = placement(&server);
                let header = owner.map(|_| db.header(X));
                let others = (db.rows(Y), db.rows(SECOND));

                let case = format!("gone: {is_gone}; owner: {owner:?}; end: {is_end}");
                for _ in 0..2 {
                    assert_eq!(server.hook(7, late.clone()), [], "{case}");
                    assert!(before == placement(&server), "{case}");
                    server.persist().unwrap();
                }
                let stored = db.header(X);
                match header {
                    Some(header) => assert_eq!(
                        stored,
                        AgentRun {
                            revision: 2,
                            ..header
                        },
                        "{case}"
                    ),
                    None => {
                        // The end is this conversation's own report that it completed.
                        let outcome = match (is_end, is_gone) {
                            (true, _) => RunOutcome::Completed,
                            (false, true) => RunOutcome::Closed,
                            (false, false) => RunOutcome::Replaced,
                        };
                        assert_eq!((stored.outcome, stored.ended_at_ms), (outcome, Some(50)));
                    },
                }
                let texts: Vec<_> = db.texts(X).into_iter().map(|(_, text)| text).collect();
                assert_eq!(texts.last().unwrap(), "late", "{case}");
                assert_eq!(texts.len(), 1 + usize::from(owner.is_some()), "{case}");
                assert_eq!((db.rows(Y), db.rows(SECOND)), others, "{case}");
                let is_ours = owner.is_none_or(|(host, _)| host == "h1");
                let finished = if is_end && is_ours { vec![X] } else { vec![] };
                assert_eq!(server.runs.take_finished(), finished, "{case}");
            }
        }
    }
}

/// The only event in the queue is the end of a conversation that has no run.
#[test]
fn queued_end_of_an_unknown_conversation_stores_its_recovered_text_once() {
    for panes in [vec![agent(7, "y")], vec![shell(9)]] {
        let db = Db::new();
        db.save(&owned_by(stored_run("y", 3), "h2", "other"));
        let mut server = Server::new(&db, "h1", "main");
        assert_eq!(server.hook(7, end("x", &["recovered"])), []);
        let commands = server.update(panes.clone());
        // The view binds the pane to Y whatever the queued event says.
        let is_on_y = panes[0].process.agent.is_some();
        assert_eq!(commands, if is_on_y { vec![set(7, Y)] } else { vec![] });
        assert_eq!(server.bound(), if is_on_y { vec![(7, Y)] } else { vec![] });
        server.persist().unwrap();
        let stored = db.header(X);
        assert_eq!(
            (stored.outcome, stored.ended_at_ms, stored.pane_id),
            (RunOutcome::Completed, Some(50), 7)
        );
        assert_eq!(db.texts(X), [(1, "recovered".to_owned())]);
        assert_eq!(server.runs.take_finished(), [X]);

        let rows = db.rows(X);
        assert_eq!(server.hook(7, end("x", &["recovered"])), []);
        server.persist().unwrap();
        assert_eq!(db.rows(X), rows);
        assert_eq!(server.runs.take_finished(), Vec::<String>::new());

        // With nothing to record there is no run to create.
        let mut server = Server::new(&db, "h1", "main");
        server.hook(7, end("w", &[]));
        server.update(panes);
        assert!(!server.runs.held.contains_key("claude:w"));
        server.persist().unwrap();
        assert!(db.rows("claude:w").0.rows.is_empty());
    }
}

#[test]
fn end_of_an_unknown_conversation_is_recorded_only_if_it_has_text() {
    let db = Db::new();
    let (mut server, _) = Server::started(&db, vec![shell(7)]);
    assert_eq!(server.hook(7, end("x", &[])), []);
    assert!(server.runs.held.is_empty());
    assert_eq!(server.hook(7, end("x", &["recovered"])), []);
    assert_eq!(
        server.outcome(X),
        (RunOutcome::Completed, Some(Pending::Edit))
    );
    assert_eq!(server.bound(), []);
    // Recording an end again adds nothing, and leaves the end time alone.
    server.event_at(7, end("x", &["recovered"]), 80).1.unwrap();
    assert_eq!(server.held(X).run.ended_at_ms, Some(50));
}

#[test]
fn only_a_matching_main_agent_end_updates_archived_settings_after_the_record_clears() {
    use yinz_types::agent::AgentSettings;
    for (session, mut fields, effort) in [
        ("x", json!({}), "low"),
        ("x", json!({"agent_id": "worker"}), "high"),
        ("x", json!({"archive_only": true}), "high"),
        ("y", json!({}), "high"),
    ] {
        let db = Db::new();
        let mut server = on_x(&db);
        let mut pane = agent(7, "x");
        pane.process.agent_settings = AgentSettings::new(Some("opus"), Some("high"));
        server.update(vec![pane, shell(9)]);
        server.update(vec![shell(7), shell(9)]);
        fields["effort"] = json!("low");
        server.hook(7, event("SessionEnd", session, fields));
        server.persist().unwrap();
        assert_eq!(
            db.header(X).header().settings,
            AgentSettings::new(Some("opus"), Some(effort))
        );
    }
}

/// The host clears a pane's record when its conversation ends, so only the binding can tell that a
/// delayed end is not about the run the pane is on.
#[test]
fn end_of_another_conversation_does_not_close_the_bound_run() {
    let db = Db::new();
    db.save(&stored_run("y", 3));
    let mut server = on_x(&db);
    server.update(vec![shell(7), shell(9)]);
    let before = placement(&server);
    assert_eq!(server.hook(7, end("y", &["late"])), []);
    assert!(before == placement(&server));
    assert_eq!(server.outcome(X), UNCHANGED);
    assert_eq!(words(&server.held(Y).run), ["original", "late"]);
    assert_eq!(server.hook(7, end("x", &[])), [(7, None)]);
    assert_eq!(server.outcome(X).0, RunOutcome::Completed);
}

#[test]
fn waiting_pane_adds_entries_and_leaves_the_holder_alone() {
    let db = Db::new();
    let mut server = on_x(&db);
    server.update(vec![agent(7, "x"), agent(8, "x")]);
    assert_eq!(server.hook(8, prompt("x", "from 8")), []);
    assert_eq!(server.hook(8, end("x", &["from w"])), []);
    assert_eq!(server.bound(), [(7, X)]);
    assert_eq!(server.outcome(X), (RunOutcome::Active, Some(Pending::Edit)));
    assert_eq!(words(&server.held(X).run), ["original", "from 8", "from w"]);
    assert!(server.runs.last_runs[&8].ended && !server.runs.last_runs[&7].ended);
    // Its agent has ended, so it does not take the run. A new event shows that it is back.
    assert_eq!(server.hook(7, end("x", &[])), [(7, None)]);
    assert_eq!(server.update(vec![shell(7), agent(8, "x")]), []);
    assert_eq!(server.hook(8, prompt("x", "back")), [set(8, X)]);
    assert_eq!(server.outcome(X), ADOPTED);
}

#[test]
fn unconfirmed_binding_gives_way_to_the_pane_that_sent_the_event() {
    for ends in [false, true] {
        let db = Db::new();
        db.save(&stored_run("x", 7));
        let (mut server, _) = Server::started(&db, vec![shell(7), shell(8)]);
        assert_eq!(server.bound(), [(7, X)]);
        if ends {
            assert_eq!(server.hook(8, end("x", &[])), []);
            assert_eq!(server.bound(), []);
            assert_eq!(server.outcome(X).0, RunOutcome::Completed);
        } else {
            assert_eq!(server.hook(8, prompt("x", "go")), [set(8, X)]);
            assert_eq!(server.bound(), [(8, X)]);
            assert_eq!(server.held(X).run.pane_id, 8);
        }
    }
}

#[test]
fn unreadable_run_is_recorded_and_merged_once_it_can_be_read() {
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Sent {
        Prompt,
        End,
        Late,
    }
    for sent in [Sent::Prompt, Sent::End, Sent::Late] {
        for (host, name) in [("h1", "main"), ("h2", "other")] {
            let case = format!("{sent:?} {host}");
            let db = Db::new();
            db.save(&owned_by(stored_run("x", 3), host, name));
            let record = if sent == Sent::Late {
                agent(7, "y")
            } else {
                shell(7)
            };
            let mut server = Server::new(&db, "h1", "main");
            db.page.set(u32::MAX);
            server.update(vec![record]);
            db.unreadable(X);
            let before = db.rows(X);
            let (commands, result) = server.event(
                7,
                match sent {
                    Sent::Prompt => prompt("x", "new"),
                    _ => end("x", &["new"]),
                },
            );
            assert!(result.unwrap_err().contains("injected"), "{case}");
            let is_prompt = sent == Sent::Prompt;
            assert_eq!(commands, if is_prompt { vec![set(7, X)] } else { vec![] });
            assert_eq!(words(&server.held(X).run), ["new"]);
            let pending = if is_prompt {
                Pending::Adopt
            } else {
                Pending::Release
            };
            assert_eq!(server.held(X).pending, Some(pending), "{case}");
            // Nothing is known about the owner, so there is nothing to summarize.
            assert_eq!(server.runs.take_finished(), Vec::<String>::new());

            assert!(server.persist().unwrap_err().contains("injected"));
            assert_eq!(db.rows(X), before, "{case}");
            assert_eq!(words(&server.held(X).run), ["new"]);

            db.heal();
            server.persist().unwrap();
            let stored = db.header(X);
            let texts = [(1, "original".to_owned()), (2, "new".to_owned())];
            assert_eq!(db.texts(X), texts, "{case}");
            let is_ours = is_prompt || host == "h1";
            let owner = if is_ours {
                server.state.owner().clone()
            } else {
                Owner::new(HostId::new(host), SessionName::new(name))
            };
            assert_eq!(stored.owner(), owner, "{case}");
            let outcome = if sent == Sent::End && host == "h1" {
                RunOutcome::Completed
            } else {
                RunOutcome::Active
            };
            assert_eq!(stored.outcome, outcome, "{case}");
        }
    }
}

#[test]
fn context_clear_names_the_run_before_it() {
    for has_end in [true, false] {
        let db = Db::new();
        let mut server = on_x(&db);
        if has_end {
            server.hook(7, end("x", &[]));
        }
        server.update(vec![agent(7, "y"), shell(9)]);
        server.hook(7, start("y", "clear"));
        assert_eq!(
            server.outcome(X).0,
            if has_end {
                RunOutcome::Completed
            } else {
                RunOutcome::Replaced
            }
        );
        let lineage = |server: &Server, id: &str| {
            let run = &server.held(id).run;
            (run.previous_run_id.clone(), run.origin_run_id.clone())
        };
        let x = || Some(X.to_owned());
        assert_eq!(lineage(&server, Y), (x(), x()));
        // The origin stays the first run, and a repeat changes nothing.
        server.update(vec![agent(7, "z"), shell(9)]);
        server.hook(7, start("z", "clear"));
        server.hook(7, start("z", "clear"));
        assert_eq!(
            lineage(&server, SECOND),
            (Some(Y.to_owned()), x()),
            "end reported: {has_end}"
        );
    }
}

#[test]
fn lineage_survives_a_rename() {
    let db = Db::new();
    let mut server = on_x(&db);
    server.hook(7, end("x", &[]));
    server.name = "renamed";
    server.update(vec![agent(7, "y"), shell(9)]);
    server.hook(7, start("y", "clear"));
    assert_eq!(server.held(Y).run.previous_run_id.as_deref(), Some(X));
}

#[test]
fn lineage_is_forgotten_once_the_pane_has_another_agent() {
    type Step = fn(&mut Server);
    let cases: [(&str, Step); 8] = [
        ("another start", |server| {
            server.hook(7, start("z", "startup"));
            server.hook(7, end("z", &[]));
            // That one became the predecessor, so forget it the same way.
            server.hook(7, start("w", "startup"));
            server.runs.bindings.clear();
        }),
        ("adoption", |server| {
            server.db.save(&owned_by(stored_run("z", 3), "h2", "other"));
            server.update(vec![agent(7, "z"), shell(9)]);
            server.runs.bindings.clear();
        }),
        ("exit", |server| {
            server.update(vec![exited(7, "x"), shell(9)]);
        }),
        ("closed pane", |server| {
            server.update(vec![shell(9)]);
        }),
        ("replaced command", |server| {
            let effects = Effects {
                panes: vec![(TerminalId::new(7), PaneChange::Replaced)],
                ..Default::default()
            };
            server.settle(&effects).unwrap();
        }),
        ("released command", |server| {
            let effects = Effects {
                panes: vec![(TerminalId::new(7), PaneChange::CommandReleased)],
                ..Default::default()
            };
            server.settle(&effects).unwrap();
        }),
        ("unconfirmed binding", |server| {
            let binding = server.runs.bindings.get_mut(&7).unwrap();
            binding.confirmed = false;
            server.hook(7, end("x", &[]));
        }),
        ("other kind", |server| {
            server.hook(7, end("x", &[]));
            server.runs.predecessors.get_mut(&7).unwrap().kind = "codex".to_owned();
        }),
    ];
    for (case, step) in cases {
        let db = Db::new();
        let mut server = on_x(&db);
        step(&mut server);
        server.update(vec![agent(7, "y"), shell(9)]);
        server.hook(7, start("y", "clear"));
        let run = &server.held(Y).run;
        assert_eq!(run.previous_run_id, None, "{case}");
        assert_eq!(run.origin_run_id, None, "{case}");
    }
}

#[test]
fn rerun_pane_ends_the_run_and_starts_without_lineage() {
    let db = Db::new();
    let mut server = on_x(&db);
    let mut rerun = agent(7, "y");
    rerun.process.terminal_command = Some("claude".to_owned());
    server.update(vec![rerun, shell(9)]);
    assert_eq!(server.outcome(X).0, RunOutcome::Replaced);
    server.hook(7, start("y", "clear"));
    assert_eq!(server.held(Y).run.previous_run_id, None);
}

#[test]
fn open_message_is_stored_on_exit_and_dropped_on_release() {
    for closes in [false, true] {
        let db = Db::new();
        let mut server = on_x(&db);
        server.hook(7, part("x", 0, false));
        // Another view with the agent still on the run keeps the message open.
        server.update(vec![agent(7, "x"), shell(9)]);
        assert!(server.runs.capture.is_open(X));
        let panes = if closes {
            vec![shell(9)]
        } else {
            vec![exited(7, "x"), shell(9)]
        };
        server.update(panes);
        assert!(!server.runs.capture.is_open(X));
        let mut expected = vec!["original".to_owned()];
        expected.extend((!closes).then(|| cut("part0 ")));
        assert_eq!(words(&server.held(X).run), expected);
        server.persist().unwrap();
        assert!(server.runs.held.is_empty());
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Before {
    Bound,
    NoRun,
    /// The first part came before the manifest was staged.
    Streaming,
}

/// The view that settles already names the next conversation.
#[test]
fn queued_message_is_stored_whole() {
    for before in [Before::Bound, Before::NoRun, Before::Streaming] {
        for is_whole in [true, false] {
            for is_gone in [false, true] {
                let case = format!("{before:?}, whole: {is_whole}, gone: {is_gone}");
                let db = Db::new();
                let mut server = if before == Before::NoRun {
                    let (server, _) = Server::started(&db, vec![shell(7), shell(9)]);
                    server
                } else {
                    on_x(&db)
                };
                if before == Before::Streaming {
                    server.hook(7, part("x", 0, false));
                }
                server.stage(if is_gone {
                    vec![shell(9)]
                } else {
                    vec![agent(7, "y"), shell(9)]
                });
                if before != Before::Streaming {
                    server.hook(7, part("x", 0, false));
                }
                server.hook(7, part("x", 1, false));
                if is_whole {
                    server.hook(7, part("x", 2, true));
                }
                if !is_gone {
                    server.hook(7, start("y", "startup"));
                }
                server.unstage();
                assert_eq!(
                    server.bound(),
                    if is_gone { vec![] } else { vec![(7, Y)] },
                    "{case}"
                );
                server.persist().unwrap();
                let mut expected = Vec::new();
                if before != Before::NoRun {
                    expected.push("original".to_owned());
                }
                if is_whole {
                    expected.push(whole());
                } else if !is_gone {
                    expected.push(cut("part0 part1 "));
                }
                let stored = load(X, &db).unwrap();
                let texts = stored.as_ref().map_or(vec![], |held| words(&held.run));
                assert_eq!(texts, expected, "{case}");
                assert_eq!(stored.is_none(), expected.is_empty(), "{case}");
                assert!(server.runs.capture.open().is_empty(), "{case}");
                assert!(!server.runs.held.contains_key(X), "{case}");
            }
        }
    }
}

#[test]
fn queued_end_and_clear_give_the_same_result_as_direct_ones() {
    let events = || [end("x", &[]), start("y", "clear")];
    let mut results = Vec::new();
    for is_queued in [true, false] {
        let db = Db::new();
        let mut server = on_x(&db);
        if is_queued {
            server.stage(vec![agent(7, "y"), shell(9)]);
            for event in events() {
                assert_eq!(server.hook(7, event), []);
            }
            assert_eq!(server.unstage(), [(7, None), set(7, Y)]);
        } else {
            server.update(vec![agent(7, "y"), shell(9)]);
            let [first, second] = events();
            assert_eq!(server.hook(7, first), [(7, None)]);
            assert_eq!(server.hook(7, second), [set(7, Y)]);
        }
        assert_eq!(server.outcome(X).0, RunOutcome::Completed);
        assert_eq!(server.held(Y).run.previous_run_id.as_deref(), Some(X));
        assert_eq!(server.held(Y).run.origin_run_id.as_deref(), Some(X));
        assert_eq!(server.runs.take_finished(), [X]);
        results.push((server.held(X).run.clone(), server.held(Y).run.clone()));
    }
    assert_eq!(results[0], results[1]);
}

/// No view ever showed the pane on X, so nothing proves that X is what its agent cleared.
#[test]
fn queued_end_of_a_restored_run_is_not_linked() {
    for has_run in [true, false] {
        let db = Db::new();
        if has_run {
            db.save(&stored_run("x", 7));
        }
        let mut server = Server::new(&db, "h1", "main");
        server.hook(7, prompt("x", "last"));
        server.hook(7, end("x", &[]));
        server.hook(7, start("y", "clear"));
        let effects = server.observe(vec![agent(7, "y")]);
        server.runs.restore(&server.state, &db).unwrap();
        server.settle(&effects).unwrap();
        assert_eq!(server.bound(), [(7, Y)]);
        assert_eq!(server.held(Y).run.previous_run_id, None);
        let outcome = if has_run {
            RunOutcome::Completed
        } else {
            RunOutcome::Replaced
        };
        assert_eq!(server.outcome(X).0, outcome);
        assert_eq!(words(&server.held(X).run).last(), Some(&"last"));
        let finished = if has_run { vec![X] } else { vec![] };
        assert_eq!(server.runs.take_finished(), finished);
    }
}

#[test]
fn queued_run_keeps_only_its_own_main_agent_settings() {
    let db = Db::new();
    let mut server = Server::new(&db, "h1", "main");
    let mut first = prompt("x", "last");
    first["model"] = json!("opus");
    first["effort"] = json!("high");
    server.hook(7, first);
    for fields in [
        json!({"agent_id":"worker", "model":"worker"}),
        json!({"archive_only":true, "model":"archive"}),
    ] {
        server.hook(7, event("Stop", "x", fields));
    }
    server.hook(7, event("SessionEnd", "x", json!({"effort":"low"})));
    server.hook(7, start("y", "clear"));
    let mut next = agent(7, "y");
    next.process.agent_settings = AgentSettings::new(Some("other"), None);
    server.update(vec![next]);
    server.persist().unwrap();
    assert_eq!(db.header(X).settings.summary(), "opus · low");
    assert_eq!(db.header(Y).settings.summary(), "other");
}

#[test]
fn run_that_ended_here_is_offered_once_for_a_summary() {
    type Step = fn(&mut Server);
    let cases: [(&str, Step, bool); 6] = [
        ("end", |s| drop(s.hook(7, end("x", &[]))), true),
        (
            "exit",
            |s| drop(s.update(vec![exited(7, "x"), shell(9)])),
            true,
        ),
        (
            "displaced",
            |s| {
                s.update(vec![agent(7, "y"), shell(9)]);
                s.hook(7, start("y", "startup"));
            },
            true,
        ),
        ("closed pane", |s| drop(s.update(vec![shell(9)])), false),
        (
            "closed with an unsaved adoption",
            |s| {
                s.runs.held.get_mut(X).unwrap().mark(Pending::Adopt);
                s.update(vec![shell(9)]);
            },
            false,
        ),
        (
            "owned elsewhere",
            |s| {
                let held = s.runs.held.get_mut(X).unwrap();
                held.run.yinz_session_name = SessionName::new("other");
                s.hook(7, end("x", &[]));
            },
            false,
        ),
    ];
    for (case, step, is_offered) in cases {
        let db = Db::new();
        let mut server = on_x(&db);
        step(&mut server);
        assert!(!server.bound().contains(&(7, X)), "{case}");
        let offered = if is_offered { vec![X] } else { vec![] };
        assert_eq!(server.runs.take_finished(), offered, "{case}");
        assert_eq!(server.runs.take_finished(), Vec::<String>::new(), "{case}");
    }
}

#[test]
fn moved_run_belongs_to_the_server_that_took_it() {
    let db = Db::new();
    let mut source = on_x(&db);
    source.update(vec![shell(9)]);
    source.persist().unwrap();
    assert_eq!(db.header(X).outcome, RunOutcome::Closed);
    assert_eq!(source.runs.take_finished(), Vec::<String>::new());

    // Text recovered before anybody took the run is ours to summarize, once.
    for expected in [vec![X], vec![]] {
        source.hook(7, end("x", &["late"]));
        source.persist().unwrap();
        assert_eq!(source.runs.take_finished(), expected);
    }

    let mut destination = Server::new(&db, "h2", "other");
    assert_eq!(destination.update(vec![agent(3, "x")]), [set(3, X)]);
    destination.persist().unwrap();
    let header = db.header(X);
    assert_eq!(header.owner(), *destination.state.owner());
    source.hook(7, end("x", &["later"]));
    source.persist().unwrap();
    assert_eq!(source.runs.take_finished(), Vec::<String>::new());
    assert_eq!(
        db.header(X),
        AgentRun {
            revision: 3,
            ..header
        }
    );
    let texts: Vec<_> = db.texts(X).into_iter().map(|(_, text)| text).collect();
    assert_eq!(texts, ["original", "late", "later"]);
}

#[test]
fn run_owned_elsewhere_takes_entries_and_keeps_its_header() {
    type Event = fn() -> Value;
    let events: [(&str, Event); 3] = [
        ("end", || {
            let mut hook = end("x", &["new"]);
            hook["effort"] = json!("high");
            hook
        }),
        ("completion", || {
            event(
                "Stop",
                "x",
                json!({"prompt_id": "p", "cwd": "/elsewhere", "last_assistant_message": "new"}),
            )
        }),
        ("prompt", || {
            let mut prompt = prompt("x", "new");
            prompt["cwd"] = json!("/elsewhere");
            prompt
        }),
    ];
    for (case, event) in events {
        for (host, name) in [("h2", "main"), ("h1", "other")] {
            let db = Db::new();
            let mut server = on_x(&db);
            // The other server's agent took the run while this one's stayed on it, and a write
            // here has already been merged with that.
            db.save(&owned_by(stored_run("x", 3), host, name));
            server.append(X, "merged");
            server.persist().unwrap();
            assert_eq!(server.bound(), [(7, X)]);
            let before = db.header(X);
            assert_eq!(before.owner().host_id.as_str(), host);

            for _ in 0..2 {
                server.hook(7, event());
                server.persist().unwrap();
            }
            let mut expected = before.clone();
            expected.revision += 1;
            assert_eq!(db.header(X), expected, "{case} {host}");
            assert_eq!(db.texts(X).len(), 3, "{case} {host}");
            assert_eq!(server.runs.take_finished(), Vec::<String>::new());
            assert_eq!(server.bound().is_empty(), case == "end");
        }
    }
}

#[test]
fn unbound_message_ends_with_its_panes_agent() {
    type Step = fn(&mut Server);
    let cases: [(&str, Step, bool); 6] = [
        (
            "exit",
            |s| drop(s.update(vec![agent(7, "x"), exited(8, "x")])),
            true,
        ),
        (
            "another conversation",
            |s| {
                s.update(vec![agent(7, "x"), agent(8, "y")]);
                s.hook(8, start("y", "startup"));
            },
            true,
        ),
        (
            "rerun",
            |s| {
                let effects = Effects {
                    panes: vec![(TerminalId::new(8), PaneChange::Replaced)],
                    ..Default::default()
                };
                s.settle(&effects).unwrap();
            },
            true,
        ),
        ("end", |s| drop(s.hook(8, end("x", &[]))), true),
        ("closed", |s| drop(s.update(vec![agent(7, "x")])), false),
        (
            "closed holder",
            |s| {
                s.update(vec![shell(7), agent(8, "x")]);
                s.update(vec![shell(7), exited(8, "x")]);
            },
            true,
        ),
    ];
    for (case, step, is_stored) in cases {
        let db = Db::new();
        db.save(&stored_run("x", 7));
        let (mut server, _) = Server::started(&db, vec![agent(7, "x"), agent(8, "x")]);
        server.hook(8, part("x", 0, false));
        let mut other = part("x", 0, false);
        other["message_id"] = json!("of 7");
        server.hook(7, other.clone());
        step(&mut server);
        let mut expected = vec!["original".to_owned()];
        expected.extend(is_stored.then(|| cut("part0 ")));
        let added = words(&server.held(X).run);
        if case == "closed holder" {
            // Both agents have gone.
            assert_eq!(added.len(), 3, "{case}");
            continue;
        }
        assert_eq!(added, expected, "{case}");
        // The holder's own message goes on.
        other["index"] = json!(1);
        other["final"] = json!(true);
        server.hook(7, other);
        assert_eq!(
            words(&server.held(X).run).last(),
            Some(&"part0 part0 "),
            "{case}"
        );
        server.persist().unwrap();
        let held: Vec<_> = server.runs.held.keys().map(String::as_str).collect();
        let mut bound: Vec<_> = server.bound().into_iter().map(|(_, run)| run).collect();
        bound.sort_unstable();
        assert_eq!(held, bound, "{case}");
    }
}

#[test]
fn codex_switch_between_batches_keeps_only_the_complete_reply() {
    let pane = |session: &str| record(7, json!({"kind":"codex","session_id":session}));
    let send = |server: &mut Server, fields: Value| {
        let hook = crate::capture::tests::hook(fields);
        let raw = serde_json::to_string(&hook).unwrap();
        assert!(raw.len() <= yinz_types::agent::HOOK_BROADCAST_MAX_BYTES);
        let event = AgentEvent::from_hook("codex", TerminalId::new(7), &hook, raw);
        server
            .runs
            .record(&server.state, &event, 100, server.db)
            .1
            .unwrap();
    };
    let answer = "a".repeat(300 * 1024);
    let digest = yinz_types::agent::message_sha256(&answer);
    let batch = |live: bool, id: &str, index: usize, digest: Option<&str>| {
        let mut fields = json!({"archive_only":true, "turn_id":"t", "message_id":id,
            "index":index, "final":index==1, "message_sha256":digest,
            "delta":if index==0 { &answer[..200*1024] } else { &answer[200*1024..] }});
        if live {
            fields["source"] = json!("codex-item");
        }
        event("MessageDisplay", "x", fields)
    };
    for live_first in [false, true] {
        for shared_id in [true, false] {
            let db = Db::new();
            let (mut server, _) = Server::started(&db, vec![pane("x")]);
            send(&mut server, start("x", "startup"));
            let id = |live| {
                if live || shared_id {
                    "answer"
                } else {
                    "offset:1"
                }
            };
            // Shared provider identity also works for older frames without a digest.
            let hash = (!shared_id).then_some(digest.as_str());
            for index in 0..2 {
                send(&mut server, batch(live_first, id(live_first), index, hash));
            }
            send(&mut server, batch(!live_first, id(!live_first), 0, hash));
            assert!(server.runs.capture.is_open("codex:x"));
            server.update(vec![pane("y")]);
            send(&mut server, start("y", "startup"));
            assert!(!server.runs.capture.is_open("codex:x"));
            server.persist().unwrap();
            send(&mut server, batch(!live_first, id(!live_first), 1, hash));
            server.persist().unwrap();
            assert_eq!(db.texts("codex:x").len(), 1);
            assert_eq!(db.texts("codex:x")[0].1, answer);
            assert_eq!(server.bound(), [(7, "codex:y")]);
        }
    }
}

#[test]
fn late_part_is_stored_as_incomplete_at_once() {
    let db = Db::new();
    let mut server = on_x(&db);
    server.update(vec![agent(7, "y"), shell(9)]);
    server.hook(7, start("y", "startup"));
    assert_eq!(server.hook(7, part("x", 0, false)), []);
    assert_eq!(
        words(&server.held(X).run),
        ["original".to_owned(), cut("part0 ")]
    );
    server.persist().unwrap();
    assert!(!server.runs.held.contains_key(X));
}

#[test]
fn unreadable_record_keeps_a_message_open() {
    let db = Db::new();
    let mut server = on_x(&db);
    server.hook(7, part("x", 0, false));
    // This record names a run that has to be read to tell whether it is the agent's.
    db.unreadable(Y);
    let panes = || vec![record(7, json!({"run_id": Y})), shell(9)];
    let effects = server.observe(panes());
    assert!(server.settle(&effects).is_err());
    assert!(server.runs.capture.is_open(X));
    assert_eq!(server.bound(), [(7, X)]);
    db.heal();
    server.hook(7, part("x", 1, true));
    assert_eq!(words(&server.held(X).run), ["original", "part0 part1 "]);
}

#[test]
fn agents_of_other_kinds_have_their_own_runs() {
    let db = Db::new();
    let (mut server, _) = Server::started(&db, vec![agent(7, "x")]);
    server.hook(7, prompt("x", "go"));
    let mut codex = pane(TerminalId::new(7), "shell", Some("zsh"));
    codex.process.agent = Some(
        serde_json::from_value(
            json!({"kind": "codex", "state": "Busy", "source": "Reported", "session_id": "x"}),
        )
        .unwrap(),
    );
    server.update(vec![codex]);
    assert_eq!(server.hook(7, prompt("x", "late")), []);
    assert_eq!(words(&server.held(X).run), ["go", "late"]);
    assert_eq!(server.bound(), [(7, X)]);
}

#[test]
fn redacted_tool_metadata_stays_out_of_the_run() {
    let db = Db::new();
    let mut server = on_x(&db);
    let tool = json!({"name": "ExitPlanMode", "call_id": "call", "turn_id": null,
        "worker_id": null, "parent_call_id": null, "source_event": "PreToolUse",
        "status": "requested", "arguments": {"text": "{\"plan\": \"safe\"}", "format": "json",
            "original_bytes": 1, "truncated": false, "redacted": true,
            "attachments_omitted": false},
        "output": null, "error": null, "duration_ms": null, "output_unavailable": false,
        "metadata_truncated": false, "metadata_redacted": true, "identity": "tool:1"});
    let call = event(
        "PreToolUse",
        "x",
        json!({"tool_name": "ExitPlanMode", "tool_use_id": "secret-call",
            "tool_input": {"plan": "secret plan"}, "tool_capture": tool}),
    );
    server.hook(7, call.clone());
    server.persist().unwrap();
    let rows = db.rows(X);
    assert_eq!(db.texts(X).last().unwrap().1, "safe");
    assert!(!format!("{rows:?}").contains("secret"));
    server.hook(7, call);
    assert_eq!(server.held(X).pending, None);
}

#[test]
fn superseded_split_report_cannot_record_a_prompt_on_the_next_process() {
    let db = Db::new();
    let mut server = on_x(&db);
    server.stage(vec![agent(7, "x")]);
    server.hook(7, prompt("x", "old process"));
    let mut replacement = agent(7, "y");
    replacement.process.process_serial = Some(1);
    server.stage(vec![replacement]);
    server.hook(7, prompt("y", "new process"));
    server.unstage();
    assert!(!words(&server.held(X).run).contains(&"old process"));
    assert_eq!(words(&server.held(Y).run), ["new process"]);
}

/// Claude keeps a conversation under the folder it was started in, and its hooks name the folder
/// the agent works in now.
#[test]
fn an_ended_run_resumes_in_the_folder_where_its_conversation_started() {
    let db = Db::new();
    let (mut server, _) = Server::started(&db, vec![agent(7, "x")]);
    for (mut hook, cwd) in [
        (start("x", "startup"), "/work"),
        (prompt("x", "look into the parser"), "/work"),
        (event("Stop", "x", json!({})), "/work/crates/parser"),
        (end("x", &[]), "/work/crates/parser"),
    ] {
        hook["cwd"] = json!(cwd);
        server.hook(7, hook);
    }
    let run = server.held(X).run.header();
    let directory = agent_proto::launch::resume_directory(&run, &run.host_id, |_| true);
    assert_eq!(directory.unwrap(), "/work");
}

#[test]
fn a_conversation_after_a_context_clear_has_its_own_start_folder() {
    let db = Db::new();
    let (mut server, _) = Server::started(&db, vec![agent(7, "x")]);
    let at = |mut hook: serde_json::Value, cwd: &str| {
        hook["cwd"] = json!(cwd);
        hook
    };
    server.hook(7, at(start("x", "startup"), "/work"));
    server.hook(7, at(prompt("x", "go"), "/work/sub"));
    server.update(vec![agent(7, "y")]);
    server.hook(7, at(start("y", "clear"), "/work/sub"));
    server.hook(7, at(prompt("y", "go"), "/elsewhere"));
    for (run, start, cwd) in [(X, "/work", "/work/sub"), (Y, "/work/sub", "/elsewhere")] {
        let run = &server.held(run).run;
        assert_eq!(run.start_cwd.as_deref(), Some(start));
        assert_eq!(run.cwd.as_deref(), Some(cwd));
    }
}

/// The folder of the event that names the conversation is the start, not that of an earlier one.
#[test]
fn a_run_gets_its_start_folder_with_its_session() {
    let db = Db::new();
    let (mut server, _) = Server::started(&db, vec![record(7, json!({}))]);
    let mut unnamed = prompt("", "first");
    unnamed["cwd"] = json!("/before");
    server.hook(7, unnamed);
    let run = server.bound()[0].1.to_owned();
    assert_eq!(server.held(&run).run.start_cwd, None);
    for cwd in ["/work", "/work/sub"] {
        let mut named = prompt("x", cwd);
        named["cwd"] = json!(cwd);
        server.hook(7, named);
        assert_eq!(server.held(&run).run.start_cwd.as_deref(), Some("/work"));
    }
    assert_eq!(server.held(&run).run.session_id, "x");
}
