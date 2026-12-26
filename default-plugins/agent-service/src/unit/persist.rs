use super::super::tests::*;
use super::*;
use agent_proto::agents::{push_summary_entry, Summary};
use serde_json::json;
use std::cell::RefCell;
use std::rc::Rc;

/// Runs of this server, of another one, and from before rows named a host. No test writes to them.
struct Bystanders(Vec<(DataRows, DataRows)>);

const BYSTANDERS: [(&str, &str, &str); 3] = [
    ("other1", "h1", "main"),
    ("other2", "h2", "other"),
    ("other3", "", "elsewhere"),
];

impl Bystanders {
    fn add(db: &Db) -> Self {
        for (session, host, name) in BYSTANDERS {
            let mut run = owned_by(stored_run(session, 40), host, name);
            run.outcome = RunOutcome::Closed;
            run.ended_at_ms = Some(2);
            db.save(&run);
        }
        Self(Self::read(db))
    }

    fn read(db: &Db) -> Vec<(DataRows, DataRows)> {
        BYSTANDERS
            .map(|(session, ..)| db.rows(&format!("claude:{session}")))
            .into()
    }

    fn assert_unchanged(&self, db: &Db) {
        assert_eq!(Self::read(db), self.0);
    }
}

fn summary(text: &str) -> Option<Summary> {
    let summary = json!({"text": text, "awaiting": false, "title": "", "hash": 0,
        "created_at_ms": 20});
    Some(serde_json::from_value(summary).unwrap())
}

fn with_entries(mut run: AgentRun, entries: Vec<RunEntry>) -> AgentRun {
    run.revision = entries.last().unwrap().revision;
    run.entries = entries;
    run
}

fn closed(mut run: AgentRun) -> AgentRun {
    run.outcome = RunOutcome::Closed;
    run.ended_at_ms = Some(10);
    run
}

fn stored_texts(db: &Db) -> Vec<String> {
    db.texts(X).into_iter().map(|(_, text)| text).collect()
}

/// The rows each write touched, as `(runs, entries)`.
fn count_writes(db: &Db) -> Rc<RefCell<Vec<(usize, usize)>>> {
    let counts = Rc::new(RefCell::new(Vec::new()));
    let log = counts.clone();
    db.on_write(move |db, mutations| {
        let runs = mutations
            .iter()
            .filter(|mutation| {
                let (Mutation::Put { entity, .. } | Mutation::Update { entity, .. }) = mutation
                else {
                    panic!("unexpected mutation: {mutation:?}");
                };
                *entity == rows::RUN_ENTITY
            })
            .count();
        log.borrow_mut().push((runs, mutations.len() - runs));
        db.local.apply(mutations)
    });
    counts
}

#[test]
fn saved_run_becomes_the_base_of_the_next_write() {
    let db = Db::new();
    let bystanders = Bystanders::add(&db);
    let (mut server, _) = Server::started(&db, vec![agent(7, "x"), shell(9)]);
    server.hook(7, prompt("x", "first"));
    let writes = count_writes(&db);
    server.persist().unwrap();
    server.persist().unwrap();
    assert_eq!(*writes.borrow(), [(1, 1)]);
    let held = server.held(X);
    assert_eq!((held.pending, held.revision), (None, db.revision(X)));
    assert_eq!((held.stored_through, held.known_through), (1, 1));
    assert_eq!(held.base, db.header(X));

    server.hook(7, end("x", &["recovered"]));
    server.persist().unwrap();
    assert_eq!(*writes.borrow(), [(1, 1), (1, 1)]);
    assert_eq!(db.header(X).outcome, RunOutcome::Completed);
    // Nothing is left to do with this run here.
    assert!(server.runs.held.is_empty());
    bystanders.assert_unchanged(&db);
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Fault {
    Entries,
    Header,
    Missing,
    /// A commit between the reads of one merge.
    Race,
}

fn inject(db: &Db, fault: Fault, racing: AgentRun) {
    let mut racing = Some(racing);
    db.on_read(move |db, request, reply| {
        let is_header = request.filter == rows::run_by_id_request(X).filter;
        let is_entries = request.entity == rows::ENTRY_ENTITY;
        match fault {
            Fault::Entries if is_entries => Err("injected".to_owned()),
            Fault::Header if is_header => Err("injected".to_owned()),
            Fault::Missing if is_header => {
                let mut rows = reply?;
                rows.rows.clear();
                Ok(rows)
            },
            Fault::Race if is_entries => {
                if let Some(run) = racing.take() {
                    db.save(&run);
                }
                reply
            },
            _ => reply,
        }
    });
}

/// The source server closed and summarized the run while this one adopted and continued it.
#[test]
fn conflict_keeps_both_timelines_and_retries_under_the_revision_it_read() {
    let shared = |revision: u64| RunEntry {
        event_id: Some("shared".to_owned()),
        ..entry(revision, "shared event")
    };
    for (second_conflict, fault, completed, summarized) in [
        (false, None, false, false),
        (true, None, false, true),
        (false, Some(Fault::Entries), true, false),
        (false, Some(Fault::Entries), false, true),
        (false, Some(Fault::Header), false, false),
        (false, Some(Fault::Missing), false, false),
        (true, Some(Fault::Race), false, true),
    ] {
        let case = format!("{second_conflict} {fault:?} {completed} {summarized}");
        let db = Db::new();
        let bystanders = Bystanders::add(&db);
        db.save(&owned_by(stored_run("x", 7), "h1", "source"));
        let (mut server, commands) = Server::started(&db, vec![agent(8, "x"), shell(9)]);
        assert_eq!(commands, [set(8, X)]);
        let held = server.runs.held.get_mut(X).unwrap();
        held.run
            .entries
            .extend([shared(2), entry(3, "destination")]);
        held.run.revision = 3;
        if summarized {
            let edited = server.runs.edit(X, &db, |run| {
                push_summary_entry(run, "local summary", 20);
                run.summary = summary("local");
                run.summarized_revision = run.revision;
            });
            edited.unwrap().unwrap();
        }
        if completed {
            server.hook(8, end("x", &[]));
        }

        let mut released = closed(with_entries(
            owned_by(stored_run("x", 7), "h1", "source"),
            vec![entry(1, "original"), entry(2, "source"), shared(3)],
        ));
        released.summary = summary("source");
        released.summarized_revision = 3;
        db.save(&released);
        let mut racing = released.clone();
        racing.entries.push(entry(4, "racing"));
        racing.revision = 4;

        if let Some(fault) = fault {
            inject(&db, fault, racing.clone());
            let before = server.runs.held.clone();
            assert!(server.persist().is_err(), "{case}");
            // Nothing held changed, so the next attempt starts from the same place.
            let held = server.held(X);
            assert_eq!(held.run, before[X].run, "{case}");
            assert_eq!(held.base, before[X].base, "{case}");
            assert_eq!(held.revision, before[X].revision, "{case}");
            assert_eq!(held.pending, before[X].pending, "{case}");
            assert_eq!(db.header(X).outcome, RunOutcome::Closed, "{case}");
            db.heal();
        }
        if second_conflict && fault.is_none() {
            // The first write finds `released`. The second one finds this.
            let mut runs = vec![None, Some(racing.clone())].into_iter();
            db.on_write(move |db, mutations| {
                if let Some(Some(run)) = runs.next() {
                    db.save(&run);
                }
                db.local.apply(mutations)
            });
            assert!(server.persist().is_err(), "{case}");
            assert_eq!(server.held(X).pending, Some(Pending::Adopt), "{case}");
            assert_eq!(db.header(X).owner().yinz_session_name.as_str(), "source");
            db.heal();
        }
        server.persist().unwrap();

        let stored = db.header(X);
        assert_eq!(stored.owner(), *server.state.owner(), "{case}");
        assert_eq!(stored.pane_id, 8, "{case}");
        let end = if completed {
            (RunOutcome::Completed, Some(50))
        } else {
            (RunOutcome::Active, None)
        };
        assert_eq!((stored.outcome, stored.ended_at_ms), end, "{case}");
        let mut expected = vec!["original", "source", "shared event"];
        expected.extend(second_conflict.then_some("racing"));
        expected.push("destination");
        expected.extend(summarized.then_some("local summary"));
        assert_eq!(stored_texts(&db), expected, "{case}");
        let revisions: Vec<_> = db.texts(X).into_iter().map(|(rev, _)| rev).collect();
        assert!(revisions.into_iter().eq(1..=stored.revision), "{case}");
        // The summary names the entry it was made from, under that entry's new revision.
        assert_eq!(
            (stored.summary, stored.summarized_revision),
            if summarized {
                (summary("local"), stored.revision)
            } else {
                (summary("source"), 3)
            },
            "{case}"
        );
        let writes = count_writes(&db);
        server.persist().unwrap();
        assert!(writes.borrow().is_empty(), "{case}");
        bystanders.assert_unchanged(&db);
    }
}

#[test]
fn header_changes_of_both_writers_are_kept() {
    let db = Db::new();
    db.save(&stored_run("x", 7));
    let (mut server, _) = Server::started(&db, vec![agent(7, "x"), shell(9)]);
    let mut moved = prompt("x", "go");
    moved["cwd"] = json!("/here");
    server.hook(7, moved);
    let mut archived = stored_run("x", 7);
    archived.summary = summary("late archive");
    archived.summarized_revision = 1;
    db.save(&archived);
    server.persist().unwrap();
    let stored = db.header(X);
    assert_eq!(stored.summary, summary("late archive"));
    assert_eq!(stored.cwd.as_deref(), Some("/here"));
    assert_eq!(server.held(X).base, stored);
}

#[test]
fn failed_write_keeps_the_change_and_does_not_stop_other_runs() {
    let db = Db::new();
    let bystanders = Bystanders::add(&db);
    db.save(&stored_run("x", 7));
    db.save(&stored_run("y", 8));
    let (mut server, _) = Server::started(&db, vec![agent(7, "x"), agent(8, "y")]);
    server.hook(7, prompt("x", "go"));
    server.hook(8, prompt("y", "go"));
    let before = db.rows(X);
    db.on_write(|db, mutations| {
        let touches_x = format!("{mutations:?}").contains(X);
        if touches_x {
            return Err(WriteError::Failed("injected".to_owned()));
        }
        db.local.apply(mutations)
    });
    let error = server.persist().unwrap_err();
    assert!(error.contains(X) && error.contains("injected"), "{error}");
    assert_eq!(db.rows(X), before);
    assert_eq!(server.held(X).pending, Some(Pending::Edit));
    assert_eq!(server.held(Y).pending, None);
    assert_eq!(db.texts(Y).len(), 2);
    db.heal();
    server.persist().unwrap();
    assert_eq!(stored_texts(&db), ["original", "go"]);
    bystanders.assert_unchanged(&db);
}

#[test]
fn write_whose_reply_was_lost_is_not_repeated() {
    for continues in [false, true] {
        let db = Db::new();
        db.save(&stored_run("x", 7));
        let (mut server, _) = Server::started(&db, vec![agent(7, "x"), shell(9)]);
        // Entries with an event id, without one, and with a payload that memory drops.
        server.hook(7, prompt("x", "asked"));
        server.hook(7, end("x", &["recovered"]));
        let held = server.runs.held.get_mut(X).unwrap();
        for revision in 4..=6 {
            let mut tool = tool(revision);
            if revision == 4 {
                tool.event_id = None;
            }
            held.run.entries.push(tool);
        }
        held.run.revision = 6;
        db.on_write(|db, mutations| {
            db.local.apply(mutations)?;
            Err(WriteError::Failed("the reply was lost".to_owned()))
        });
        assert!(server.persist().is_err());
        db.heal();
        let rows = db.rows(X);
        if continues {
            server.append(X, "more");
        }
        server.persist().unwrap();
        if continues {
            let entries = rows::entries_from_rows(&db.rows(X).1).remove(X).unwrap();
            assert_eq!(entries.len(), 7);
            assert_eq!(entries[6], entry(7, "more"));
        } else {
            assert_eq!(db.rows(X), rows);
        }
        assert!(server.runs.held.is_empty());
    }
}

/// This server's pane stays on a run that another server's agent has taken.
#[test]
fn no_later_change_reaches_the_header_of_a_run_that_was_taken() {
    type Step = fn(&mut Server);
    let cases: [(&str, Step, usize); 6] = [
        (
            "event",
            |s| {
                let mut prompt = prompt("x", "from here");
                prompt["cwd"] = json!("/here");
                s.hook(7, prompt);
            },
            1,
        ),
        (
            "relocation",
            |s| {
                let mut moved = agent(7, "x");
                moved.process.host = Some("build-box".to_owned());
                s.update(vec![moved, shell(9)]);
            },
            0,
        ),
        (
            "rename",
            |s| {
                s.name = "renamed";
                s.update(vec![agent(7, "x"), shell(9)]);
            },
            0,
        ),
        ("release", |s| drop(s.update(vec![shell(9)])), 0),
        ("end", |s| drop(s.hook(7, end("x", &[]))), 0),
        (
            "rename and event",
            |s| {
                s.name = "renamed";
                s.update(vec![agent(7, "x"), shell(9)]);
                s.hook(7, prompt("x", "from here"));
            },
            1,
        ),
    ];
    for (host, name) in [("h2", "main"), ("h1", "other")] {
        for (case, step, added) in cases {
            for is_known in [true, false] {
                let case = format!("{case} on {host}, takeover known: {is_known}");
                let db = Db::new();
                let bystanders = Bystanders::add(&db);
                db.save(&stored_run("x", 7));
                let (mut server, _) = Server::started(&db, vec![agent(7, "x"), shell(9)]);
                server.append(X, "unsaved");
                let mut taken = owned_by(stored_run("x", 3), host, name);
                taken.cwd = Some("/there".to_owned());
                db.save(&taken);
                if is_known {
                    server.persist().unwrap();
                    assert_eq!(server.bound(), [(7, X)], "{case}");
                }
                let writes = count_writes(&db);
                step(&mut server);
                server.persist().unwrap();
                if is_known && added == 0 {
                    assert!(writes.borrow().is_empty(), "{case}");
                }
                taken.revision = 2 + added as u64;
                let stored = db.header(X);
                taken.entries.clear();
                assert_eq!(stored, taken, "{case}");
                let mut texts = vec!["original", "unsaved"];
                texts.extend(vec!["from here"; added]);
                assert_eq!(stored_texts(&db), texts, "{case}");
                bystanders.assert_unchanged(&db);
            }
        }
    }
}

#[test]
fn obsolete_release_adds_its_entries_to_the_destination() {
    let db = Db::new();
    db.save(&stored_run("x", 7));
    let (mut source, _) = Server::started(&db, vec![agent(7, "x"), shell(8)]);
    source.append(X, "source");
    let mut destination = Server::new(&db, "h2", "main");
    destination.update(vec![agent(3, "x")]);
    destination.append(X, "destination");
    destination.persist().unwrap();
    let header = db.header(X);

    source.update(vec![shell(8)]);
    source.persist().unwrap();
    assert_eq!(
        db.header(X),
        AgentRun {
            revision: 3,
            ..header
        }
    );
    assert_eq!(stored_texts(&db), ["original", "destination", "source"]);
    assert!(source.runs.held.is_empty());
    // The destination goes on from there.
    destination.append(X, "more");
    destination.persist().unwrap();
    assert_eq!(
        stored_texts(&db),
        ["original", "destination", "source", "more"]
    );
}

#[test]
fn unsaved_adoption_that_ended_leaves_an_active_run_with_its_source() {
    for (source_writes, source_ended) in [(false, false), (true, false), (true, true)] {
        let db = Db::new();
        db.save(&stored_run("x", 7));
        let mut destination = Server::new(&db, "h1", "destination");
        destination.update(vec![agent(3, "x"), shell(4)]);
        destination.append(X, "destination");
        fail_writes(&db);
        assert!(destination.persist().is_err());
        db.heal();
        destination.update(vec![shell(4)]);
        let mut source = stored_run("x", 7);
        if source_ended {
            source = closed(source);
        }
        let mut texts = vec!["original"];
        if source_writes {
            source = with_entries(source, vec![entry(1, "original"), entry(2, "source")]);
            db.save(&source);
            texts.push("source");
        }
        texts.push("destination");
        destination.persist().unwrap();
        let stored = db.header(X);
        if source_ended {
            assert_eq!(stored.owner(), *destination.state.owner());
            assert_eq!((stored.pane_id, stored.ended_at_ms), (3, Some(99)));
        } else {
            source.entries.clear();
            source.revision = texts.len() as u64;
            assert_eq!(stored, source);
        }
        assert_eq!(stored_texts(&db), texts);
        assert!(destination.runs.held.is_empty());
    }
}

#[test]
fn release_after_an_unsaved_rename_survives_a_conflict() {
    for stored_host in ["h1", ""] {
        let db = Db::new();
        let run = || owned_by(stored_run("x", 7), stored_host, "main");
        db.save(&run());
        let (mut server, _) = Server::started(&db, vec![agent(7, "x"), shell(9)]);
        server.name = "renamed";
        server.update(vec![shell(9)]);
        // A late archive summary advances the row under the old name.
        let mut archived = run();
        archived.summary = summary("archive");
        db.save(&archived);
        server.persist().unwrap();
        let stored = db.header(X);
        assert_eq!(stored.owner(), *server.state.owner());
        assert_eq!(stored.outcome, RunOutcome::Closed);
        assert_eq!(stored.summary, summary("archive"));
    }
}

/// Another pane of this server took the run, so its adoption is unsaved too.
#[test]
fn release_after_an_unsaved_adoption_and_rename_survives_a_conflict() {
    for stored_host in ["h1", ""] {
        for retries in [false, true] {
            let case = format!("stored host: {stored_host:?}, retries: {retries}");
            let db = Db::new();
            let mut run = owned_by(stored_run("x", 7), stored_host, "main");
            db.save(&run);
            let (mut server, _) =
                Server::started(&db, vec![agent(7, "x"), agent(8, "x"), shell(9)]);
            server.update(vec![agent(8, "x"), shell(9)]);
            assert_eq!(server.held(X).pending, Some(Pending::Adopt), "{case}");
            server.name = "renamed";
            if retries {
                // The merge succeeds under this name, but its write does not.
                server.update(vec![agent(8, "x"), shell(9)]);
                run.summary = summary("first");
                db.save(&run);
                db.on_write(|_, _| Err(WriteError::Conflict("injected".to_owned())));
                assert!(server.persist().is_err(), "{case}");
                db.heal();
                assert_eq!(server.held(X).pending, Some(Pending::Adopt), "{case}");
                server.name = "renamed again";
            }
            server.update(vec![shell(9)]);
            run.summary = summary("archive");
            db.save(&run);
            server.persist().unwrap();
            let stored = db.header(X);
            assert_eq!(stored.owner(), *server.state.owner(), "{case}");
            assert_eq!(stored.outcome, RunOutcome::Closed, "{case}");
            assert_eq!(
                (stored.pane_id, stored.ended_at_ms),
                (8, Some(99)),
                "{case}"
            );
            assert_eq!(stored.summary, summary("archive"), "{case}");
            assert_eq!(stored_texts(&db), ["original"], "{case}");
            assert!(server.runs.held.is_empty(), "{case}");
        }
    }
}

/// The source is a session of the same host, so only its name tells the two apart.
#[test]
fn rename_after_an_unsaved_adoption_leaves_an_active_run_with_its_source() {
    let db = Db::new();
    db.save(&stored_run("x", 7));
    let mut destination = Server::new(&db, "h1", "destination");
    destination.update(vec![agent(3, "x"), shell(4)]);
    destination.name = "renamed";
    destination.update(vec![agent(3, "x"), shell(4)]);
    destination.update(vec![shell(4)]);
    let mut source = stored_run("x", 7);
    source.summary = summary("source");
    db.save(&source);
    let before = db.rows(X);
    destination.persist().unwrap();
    assert_eq!(db.rows(X), before);
    assert!(destination.runs.held.is_empty());
}

/// The row already names this server, but no reply said so before the rename.
#[test]
fn release_after_a_rename_closes_a_run_whose_adoption_was_stored_without_a_reply() {
    let db = Db::new();
    db.save(&stored_run("x", 7));
    let mut server = Server::new(&db, "h1", "destination");
    server.update(vec![agent(3, "x"), shell(4)]);
    db.on_write(|db, mutations| {
        db.local.apply(mutations)?;
        Err(WriteError::Failed("the reply was lost".to_owned()))
    });
    assert!(server.persist().is_err());
    db.heal();
    assert_eq!(db.header(X).owner(), *server.state.owner());
    server.name = "renamed";
    server.update(vec![shell(4)]);
    server.persist().unwrap();
    let stored = db.header(X);
    assert_eq!(stored.owner(), *server.state.owner());
    assert_eq!(stored.outcome, RunOutcome::Closed);
}

fn lose_replies(db: &Db) {
    db.on_write(|db, mutations| {
        db.local.apply(mutations)?;
        Err(WriteError::Failed("the reply was lost".to_owned()))
    });
}

fn fail_writes(db: &Db) {
    db.on_write(|_, _| Err(WriteError::Failed("injected".to_owned())));
}

fn rename(server: &mut Server, name: &'static str, pane: PaneInfo) {
    server.name = name;
    server.update(vec![pane, shell(9)]);
}

/// The store has the first new name, but this server learns that only after the second rename.
#[test]
fn run_whose_rename_was_stored_without_a_reply_follows_the_next_rename() {
    for (stored_host, newest) in [
        ("h1", "renamed again"),
        ("", "renamed again"),
        ("h1", "main"),
    ] {
        for closes_before_merge in [true, false] {
            for fails_again in [false, true] {
                for archived in [false, true] {
                    let case = format!(
                        "{stored_host:?} to {newest}, closes first: {closes_before_merge}, \
                         fails again: {fails_again}, archived: {archived}"
                    );
                    let db = Db::new();
                    let bystanders = Bystanders::add(&db);
                    db.save(&owned_by(stored_run("x", 7), stored_host, "main"));
                    let (mut server, _) = Server::started(&db, vec![agent(7, "x"), shell(9)]);
                    rename(&mut server, "renamed", agent(7, "x"));
                    lose_replies(&db);
                    assert!(server.persist().is_err(), "{case}");
                    if fails_again {
                        // A later write that does fail does not hide the one that did not.
                        server.hook(7, prompt("x", "go"));
                        fail_writes(&db);
                        assert!(server.persist().is_err(), "{case}");
                    }
                    db.heal();
                    if archived {
                        let mut run = db.header(X);
                        run.summary = summary("archive");
                        db.write(vec![rows::run_mutation(&run, db.revision(X))]);
                    }

                    rename(&mut server, newest, agent(7, "x"));
                    if !closes_before_merge {
                        server.persist().unwrap();
                        assert_eq!(db.header(X).owner(), *server.state.owner(), "{case}");
                    }
                    server.update(vec![shell(9)]);
                    server.persist().unwrap();

                    let stored = db.header(X);
                    assert_eq!(stored.owner(), *server.state.owner(), "{case}");
                    assert_eq!(stored.outcome, RunOutcome::Closed, "{case}");
                    assert_eq!(stored.ended_at_ms, Some(99), "{case}");
                    assert_eq!(stored.summary.is_some(), archived, "{case}");
                    let mut texts = vec!["original"];
                    texts.extend(fails_again.then_some("go"));
                    assert_eq!(stored_texts(&db), texts, "{case}");
                    assert!(server.runs.held.is_empty(), "{case}");
                    bystanders.assert_unchanged(&db);
                }
            }
        }
    }
}

/// The write under the first new name really failed, and a new session with that name has the run.
#[test]
fn name_of_a_failed_write_is_not_ours_once_another_session_has_the_run() {
    for closes_before_merge in [true, false] {
        for (pane, has_entry) in [(3, false), (7, true)] {
            let case = format!("closes first: {closes_before_merge}, taken by pane {pane}");
            let db = Db::new();
            db.save(&stored_run("x", 7));
            let (mut server, _) = Server::started(&db, vec![agent(7, "x"), shell(9)]);
            rename(&mut server, "renamed", agent(7, "x"));
            if has_entry {
                server.append(X, "unsaved");
            }
            fail_writes(&db);
            assert!(server.persist().is_err(), "{case}");
            db.heal();
            rename(&mut server, "renamed again", agent(7, "x"));

            let mut taker = Server::new(&db, "h1", "renamed");
            taker.update(vec![agent(pane, "x")]);
            taker.persist().unwrap();
            let taken = db.header(X);
            assert_eq!(taken.owner().yinz_session_name.as_str(), "renamed");

            if !closes_before_merge {
                server.persist().unwrap();
            }
            server.update(vec![shell(9)]);
            server.persist().unwrap();
            let stored = AgentRun {
                revision: taken.revision,
                ..db.header(X)
            };
            assert_eq!(stored, taken, "{case}");
            let mut texts = vec!["original"];
            texts.extend(has_entry.then_some("unsaved"));
            assert_eq!(stored_texts(&db), texts, "{case}");
        }
    }
}

/// A failed write of entries for another server's run names that server, not this one.
#[test]
fn failed_write_to_another_servers_run_does_not_make_it_ours() {
    let db = Db::new();
    let mut foreign = owned_by(stored_run("x", 3), "h1", "other");
    db.save(&foreign);
    let (mut server, _) = Server::started(&db, vec![shell(7)]);
    server.hook(7, end("x", &["recovered"]));
    lose_replies(&db);
    assert!(server.persist().is_err());
    db.heal();
    assert!(server.held(X).unconfirmed.is_empty());
    rename(&mut server, "renamed", shell(7));
    server.persist().unwrap();
    foreign.entries.clear();
    foreign.revision = 2;
    assert_eq!(db.header(X), foreign);
    assert_eq!(stored_texts(&db), ["original", "recovered"]);
}

#[test]
fn headers_of_failed_writes_are_bounded_and_kept_until_the_owner_is_known() {
    for settles_by_merge in [false, true] {
        let db = Db::new();
        db.save(&stored_run("x", 7));
        let (mut server, _) = Server::started(&db, vec![agent(7, "x"), shell(9)]);
        fail_writes(&db);
        for step in 0..MAX_UNCONFIRMED + 3 {
            let mut moved = prompt("x", &format!("prompt {step}"));
            moved["cwd"] = json!(format!("/{step}"));
            server.hook(7, moved);
            assert!(server.persist().is_err());
            // A repeated attempt adds nothing.
            assert!(server.persist().is_err());
            let kept = server.held(X).unconfirmed.len();
            assert_eq!(kept, (step + 1).min(MAX_UNCONFIRMED));
        }
        db.heal();
        if settles_by_merge {
            let mut archived = stored_run("x", 7);
            archived.summary = summary("archive");
            db.save(&archived);
        }
        server.persist().unwrap();
        assert!(server.held(X).unconfirmed.is_empty());
        assert_eq!(db.header(X).summary.is_some(), settles_by_merge);
    }
}

#[test]
fn rename_does_not_give_a_taken_run_half_of_our_name() {
    let db = Db::new();
    db.save(&stored_run("x", 7));
    let (mut server, _) = Server::started(&db, vec![agent(7, "x"), shell(9)]);
    server.name = "renamed";
    server.update(vec![agent(7, "x"), shell(9)]);
    assert_eq!(server.held(X).pending, Some(Pending::Edit));
    db.save(&owned_by(stored_run("x", 3), "h2", "main"));
    let before = db.rows(X);
    server.persist().unwrap();
    assert_eq!(db.rows(X), before);
    assert_eq!(server.held(X).pending, None);
}

#[test]
fn rename_leaves_a_pending_run_of_another_server_alone() {
    let db = Db::new();
    let mut foreign = owned_by(stored_run("x", 3), "h2", "other");
    db.save(&foreign);
    let (mut server, _) = Server::started(&db, vec![shell(7)]);
    server.hook(7, end("x", &["recovered"]));
    assert_eq!(server.held(X).pending, Some(Pending::Edit));
    server.name = "renamed";
    server.update(vec![shell(7)]);
    server.persist().unwrap();
    foreign.entries.clear();
    foreign.revision = 2;
    assert_eq!(db.header(X), foreign);
}

#[test]
fn summary_of_another_servers_run_is_written_only_after_it_ended() {
    for has_ended in [false, true] {
        for is_racing in [false, true] {
            let case = format!("ended: {has_ended}, racing: {is_racing}");
            let db = Db::new();
            let mut run = owned_by(stored_run("x", 3), "h2", "other");
            if has_ended {
                run = closed(run);
            }
            run.summary = summary("theirs");
            // In a race, this server still owns the run when it writes the summary.
            let ours = stored_run("x", 7);
            db.save(if is_racing { &ours } else { &run });
            let (mut server, _) = Server::started(&db, vec![shell(7)]);
            let edited = server.runs.edit(X, &db, |run| {
                push_summary_entry(run, "made here", 20);
                run.summary = summary("ours");
                run.summarized_revision = run.revision;
                run.cwd = Some("/here".to_owned());
                run.revision
            });
            assert_eq!(edited.unwrap(), Some(2), "{case}");
            if is_racing {
                db.save(&run);
            }
            server.persist().unwrap();
            let mut expected = run.clone();
            expected.entries.clear();
            expected.revision = 2;
            if has_ended {
                expected.summary = summary("ours");
                expected.summarized_revision = 2;
            }
            // A header is ours or theirs as a whole. This one is theirs.
            assert_eq!(db.header(X), expected, "{case}");
            assert_eq!(stored_texts(&db), ["original", "made here"], "{case}");
        }
    }
}

#[test]
fn edit_reports_a_missing_run_and_ignores_an_empty_change() {
    let db = Db::new();
    db.save(&stored_run("x", 7));
    let (mut server, _) = Server::started(&db, vec![agent(7, "x"), shell(8)]);
    assert_eq!(server.runs.edit(Y, &db, |_| ()).unwrap(), None);
    assert_eq!(server.runs.edit(X, &db, |_| 5).unwrap(), Some(5));
    assert_eq!(server.held(X).pending, None);
    assert_eq!(server.runs.run_on(TerminalId::new(7)), Some(X));
    assert_eq!(server.runs.run_on(TerminalId::new(8)), None);
    db.unreadable(Y);
    assert!(server.runs.edit(Y, &db, |_| ()).is_err());
}

#[test]
fn legacy_run_is_claimed_by_its_next_write() {
    for advanced in [false, true] {
        let db = Db::new();
        let legacy = || owned_by(stored_run("x", 7), "", "main");
        db.save(&legacy());
        let (mut server, _) = Server::started(&db, vec![agent(7, "x")]);
        server.hook(7, prompt("x", "go"));
        if advanced {
            db.save(&with_entries(
                legacy(),
                vec![entry(1, "original"), entry(2, "theirs")],
            ));
        }
        server.persist().unwrap();
        assert_eq!(db.header(X).owner(), *server.state.owner());
        assert_eq!(stored_texts(&db).len(), 2 + usize::from(advanced));
    }

    // One with another session's name is not ours.
    let db = Db::new();
    db.save(&owned_by(stored_run("x", 7), "", "other"));
    let (mut server, _) = Server::started(&db, vec![shell(7)]);
    server.hook(7, end("x", &["recovered"]));
    server.persist().unwrap();
    assert_eq!(
        db.header(X).owner(),
        Owner::new(HostId::new(""), SessionName::new("other"))
    );
    assert_eq!(stored_texts(&db), ["original", "recovered"]);
}

#[test]
fn entries_above_the_stored_header_are_not_taken_for_local_ones() {
    let db = Db::new();
    db.save(&stored_run("x", 7));
    let host = HostId::new("h1");
    db.write(vec![rows::entry_mutation(X, &host, &entry(2, "above"))]);
    let (mut server, _) = Server::started(&db, vec![agent(7, "x")]);
    assert_eq!(server.held(X).known_through, 2);
    server.hook(7, prompt("x", "local"));
    db.save(&with_entries(
        stored_run("x", 7),
        vec![entry(1, "original"), entry(2, "above"), entry(3, "theirs")],
    ));
    server.persist().unwrap();
    assert_eq!(stored_texts(&db), ["original", "above", "theirs", "local"]);
}

/// Store a run the way it was stored before entries had rows, with its history in the payload.
fn save_inline(db: &Db, run: &AgentRun) {
    let mut write = rows::run_mutation(run, db.revision(&run.id));
    let Mutation::Put { values, .. } = &mut write else {
        panic!("a whole run is a put");
    };
    for (column, value) in values {
        if column == "payload" {
            *value = DataValue::Text(serde_json::to_string(run).unwrap());
        }
    }
    db.write(vec![write]);
}

fn inline_run() -> AgentRun {
    with_entries(
        stored_run("x", 7),
        vec![entry(1, "original"), tool(2), entry(3, "third"), tool(4)],
    )
}

#[test]
fn inline_history_is_stored_with_rows_after_a_conflict() {
    let db = Db::new();
    save_inline(&db, &inline_run());
    let (mut server, _) = Server::started(&db, vec![agent(7, "x")]);
    server.hook(7, prompt("x", "local"));
    save_inline(&db, &inline_run());
    server.persist().unwrap();
    assert!(db.header(X).entries.is_empty());
    let entries = rows::entries_from_rows(&db.rows(X).1).remove(X).unwrap();
    assert_eq!(entries[..4], inline_run().entries);
    assert_eq!((entries.len(), entries[4].text.as_str()), (5, "local"));
}

/// The merge finds nothing to write, so the payload still has the only copy of the history.
#[test]
fn inline_history_survives_a_merge_that_writes_nothing() {
    let db = Db::new();
    save_inline(&db, &inline_run());
    let mut server = Server::new(&db, "h1", "main");
    db.unreadable(X);
    let effects = server.observe(vec![agent(7, "x")]);
    assert!(server.settle(&effects).is_err());
    let (_, result) = server.event(7, start("x", "resume"));
    assert!(result.is_err());
    db.heal();
    let before = db.rows(X);
    server.persist().unwrap();
    assert_eq!(db.rows(X), before);
    let held = server.held(X);
    assert_eq!((held.pending, held.stored_through), (None, 0));

    server.hook(7, prompt("x", "local"));
    server.persist().unwrap();
    assert!(db.header(X).entries.is_empty());
    let entries = rows::entries_from_rows(&db.rows(X).1).remove(X).unwrap();
    assert_eq!(entries[..4], inline_run().entries);
    assert_eq!((entries.len(), entries[4].text.as_str()), (5, "local"));
}

#[test]
fn long_history_is_written_by_its_new_entries_only() {
    let db = Db::new();
    let entries: Vec<_> = (1..=8000)
        .map(|revision| {
            if revision % 10 == 0 {
                entry(revision, "prose")
            } else {
                tool(revision)
            }
        })
        .collect();
    db.save(&with_entries(stored_run("x", 7), entries));
    db.page.set(1000);
    let (mut server, _) = Server::started(&db, vec![agent(7, "x")]);
    assert_eq!(server.held(X).run.entries.len(), 801);

    let writes = count_writes(&db);
    let call = |id: &str| {
        let tool = json!({"name": "Bash", "call_id": id, "turn_id": null, "worker_id": null,
            "parent_call_id": null, "source_event": "PostToolUse", "status": "succeeded",
            "arguments": null, "output": null, "error": null, "duration_ms": null,
            "output_unavailable": false, "metadata_truncated": false, "metadata_redacted": false,
            "identity": id});
        let fields = json!({"tool_name": "Bash", "tool_use_id": id, "tool_capture": tool});
        event("PostToolUse", "x", fields)
    };
    for id in ["new-1", "new-2", "tool-3", "new-1", "tool-7999"] {
        server.hook(7, call(id));
        server.persist().unwrap();
    }
    assert_eq!(*writes.borrow(), [(1, 1), (1, 1)]);
    assert_eq!(db.header(X).revision, 8002);
    // Only the latest tool payload stays in memory.
    let held = server.held(X);
    assert_eq!(held.run.entries.len(), 801);
    assert_eq!(held.tool_ids.len(), 7201);

    // A merge reads the history again and still writes one entry.
    server.hook(7, prompt("x", "go"));
    let mut archived = db.header(X);
    archived.summary = summary("archive");
    db.write(vec![rows::run_mutation(&archived, db.revision(X))]);
    server.persist().unwrap();
    assert_eq!(writes.borrow()[2..], [(1, 1), (1, 1)]);
    assert_eq!(db.header(X).revision, 8003);
    assert_eq!(server.held(X).run.entries.len(), 802);
}

fn started_in(start_cwd: Option<&str>) -> AgentRun {
    AgentRun {
        cwd: Some("/work".to_owned()),
        start_cwd: start_cwd.map(str::to_owned),
        ..stored_run("x", 7)
    }
}

/// A prompt from the folder that the agent moved to.
fn moved_prompt(text: &str) -> serde_json::Value {
    let mut moved = prompt("x", text);
    moved["cwd"] = json!("/work/sub");
    moved
}

fn stored_folders(db: &Db) -> (Option<String>, Option<String>) {
    let run = db.header(X);
    (run.start_cwd, run.cwd)
}

fn folders(start_cwd: Option<&str>, cwd: &str) -> (Option<String>, Option<String>) {
    (start_cwd.map(str::to_owned), Some(cwd.to_owned()))
}

/// The hook that a server records after a failed read names the folder of the moment.
#[test]
fn a_run_that_could_not_be_read_does_not_get_a_guessed_start_folder() {
    for (stored, start) in [
        (Some(started_in(None)), None),
        (Some(started_in(Some("/work"))), Some("/work")),
        // Without a row the hook is the first one of its conversation.
        (None, Some("/work/sub")),
    ] {
        let db = Db::new();
        if let Some(run) = &stored {
            db.save(run);
        }
        let mut server = Server::new(&db, "h1", "main");
        db.page.set(u32::MAX);
        server.update(vec![shell(7)]);
        db.unreadable(X);
        assert!(server.event(7, moved_prompt("new")).1.is_err());
        db.heal();
        server.persist().unwrap();
        assert_eq!(db.header(X).start_cwd.as_deref(), start);
        assert_eq!(db.texts(X).len(), 1 + usize::from(stored.is_some()));
    }
}

#[test]
fn a_stored_run_without_a_start_folder_keeps_none() {
    let db = Db::new();
    db.save(&started_in(None));
    let (mut server, _) = Server::started(&db, vec![agent(7, "x")]);
    server.hook(7, moved_prompt("new"));
    server.persist().unwrap();
    assert_eq!(stored_folders(&db), folders(None, "/work/sub"));
}

#[test]
fn a_merge_keeps_the_start_folder_that_is_stored_or_restores_a_dropped_one() {
    for (stored, start) in [(Some("/other"), "/other"), (None, "/work")] {
        let db = Db::new();
        db.save(&started_in(Some("/work")));
        let (mut server, _) = Server::started(&db, vec![agent(7, "x")]);
        db.save(&started_in(stored));
        server.hook(7, moved_prompt("new"));
        server.persist().unwrap();
        assert_eq!(stored_folders(&db), folders(Some(start), "/work/sub"));
        assert_eq!(stored_texts(&db), ["original", "new"]);
    }
}

/// An older server adds to the run and drops the folder before this one learns that its own write
/// was stored.
#[test]
fn a_write_without_a_reply_is_recognized_after_an_older_server_drops_the_start_folder() {
    let db = Db::new();
    db.save(&started_in(Some("/work")));
    let (mut server, _) = Server::started(&db, vec![agent(7, "x"), shell(9)]);
    lose_replies(&db);
    rename(&mut server, "renamed", agent(7, "x"));
    assert!(server.persist().is_err());
    db.heal();
    let mut dropped = db.header(X);
    assert_eq!(dropped.owner().yinz_session_name.as_str(), "renamed");
    dropped.start_cwd = None;
    db.write(vec![rows::run_mutation(&dropped, db.revision(X))]);

    rename(&mut server, "renamed again", agent(7, "x"));
    server.persist().unwrap();
    assert_eq!(db.header(X).owner(), *server.state.owner());
    assert_eq!(stored_folders(&db), folders(Some("/work"), "/work"));
}
