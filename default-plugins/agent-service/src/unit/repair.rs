use super::super::tests::*;
use super::*;
use serde_json::{json, Value};

/// A server whose pane 7 is on X, with nothing unsaved.
fn on_x(db: &Db) -> Server<'_> {
    db.save(&stored_run("x", 7));
    Server::started(db, vec![agent(7, "x"), shell(9)]).0
}

fn message(source: &str) -> Value {
    json!({"source_id": format!("claude:x:w:{source}"), "worker_id": "w", "turn_id": source,
        "created_at_ms": 5, "text": source, "incomplete": false})
}

/// Build the request from a snapshot the way `yinz agent history-repair` does, through JSON.
fn request(snapshot: &RepairSnapshot, apply: bool, messages: &[Value]) -> RepairRequest {
    let snapshot = serde_json::to_value(snapshot).unwrap();
    serde_json::from_value(json!({
        "run_id": X, "apply": apply, "expected_rev": snapshot["expected_rev"],
        "expected_revision": snapshot["run"]["revision"], "messages": messages,
    }))
    .unwrap()
}

impl Server<'_> {
    fn snapshot(&self) -> RepairSnapshot {
        self.runs.repair_snapshot(X, self.db).unwrap()
    }

    fn repair(&mut self, apply: bool, messages: &[Value]) -> RepairReport {
        let request = request(&self.snapshot(), apply, messages);
        self.runs.repair(request, 70, self.db).unwrap()
    }
}

fn held(server: &Server) -> Vec<(AgentRun, DataRevision, Option<Pending>)> {
    let held = server.runs.held.values();
    held.map(|held| (held.run.clone(), held.revision, held.pending))
        .collect()
}

#[test]
fn preview_changes_nothing_and_apply_can_be_repeated() {
    for is_held in [true, false] {
        let db = Db::new();
        let mut server = on_x(&db);
        if !is_held {
            server.hook(7, end("x", &[]));
            server.persist().unwrap();
            assert!(server.runs.held.is_empty());
        }
        let (rows, before) = (db.rows(X), held(&server));
        let messages = [message("first"), message("second")];
        let preview = server.repair(false, &messages);
        assert_eq!(db.rows(X), rows);
        assert_eq!(held(&server), before);
        assert_eq!(
            serde_json::to_value(&preview).unwrap(),
            json!({"run_id": X, "applied": false, "added": 2, "messages": [
                {"revision": 2, "worker_id": "w", "created_at_ms": 5, "text": "first"},
                {"revision": 3, "worker_id": "w", "created_at_ms": 5, "text": "second"},
            ]})
        );

        let header = db.header(X);
        let applied = server.repair(true, &messages);
        assert_eq!(
            applied,
            RepairReport {
                applied: true,
                ..preview
            }
        );
        assert_eq!(
            db.header(X),
            AgentRun {
                revision: 3,
                ..header
            }
        );
        let expected = [(1, "original"), (2, "first"), (3, "second")];
        assert_eq!(
            db.texts(X),
            expected.map(|(revision, text)| (revision, text.to_owned()))
        );

        let rows = db.rows(X);
        for apply in [false, true] {
            assert_eq!(server.repair(apply, &messages).added, 0);
            assert_eq!(db.rows(X), rows);
        }
        // One that is found later can still be added, and capture goes on after it.
        assert_eq!(
            server
                .repair(true, &[messages[0].clone(), message("later")])
                .added,
            1
        );
        assert_eq!(server.bound(), if is_held { vec![(7, X)] } else { vec![] });
        server.hook(7, prompt("x", "next"));
        server.persist().unwrap();
        assert_eq!(db.texts(X).last(), Some(&(5, "next".to_owned())));
    }
}

#[test]
fn repair_of_a_changed_run_is_refused_and_never_merged() {
    let db = Db::new();
    let mut server = on_x(&db);
    let snapshot = server.snapshot();
    let mut changed = stored_run("x", 7);
    changed.cwd = Some("/changed".to_owned());
    db.save(&changed);
    let rows = db.rows(X);
    for apply in [false, true] {
        let request = request(&snapshot, apply, &[message("late")]);
        let error = server.runs.repair(request, 70, &db).unwrap_err();
        assert!(error.to_string().starts_with("history repair conflict"));
    }
    assert_eq!(db.rows(X), rows);

    // The held copy is older than that write. It is read again, so a new snapshot works.
    let fresh = server.snapshot();
    assert_eq!(fresh.run.cwd.as_deref(), Some("/changed"));
    let mut racing = changed.clone();
    racing.revision = 2;
    racing.entries.push(entry(2, "racing"));
    db.race(vec![racing]);
    let before = held(&server);
    let request = request(&fresh, true, &[message("late")]);
    let error = server.runs.repair(request, 70, &db).unwrap_err();
    assert!(error.to_string().starts_with("history repair conflict"));
    assert_eq!(held(&server), before);
    let texts = ["original", "racing"].map(str::to_owned);
    let stored: Vec<_> = db.texts(X).into_iter().map(|(_, text)| text).collect();
    assert_eq!(stored, texts);
}

#[test]
fn failed_repair_changes_nothing() {
    let db = Db::new();
    let mut server = on_x(&db);
    let snapshot = server.snapshot();
    let (rows, before) = (db.rows(X), held(&server));
    db.on_write(|_, _| Err(WriteError::Failed("injected".to_owned())));
    let failing = request(&snapshot, true, &[message("late")]);
    let error = server
        .runs
        .repair(failing, 70, &db)
        .unwrap_err()
        .to_string();
    assert!(error.contains("injected") && !error.contains("conflict"));
    db.heal();
    let mut invalid = message("late");
    invalid["source_id"] = json!("claude:y:w:late");
    let invalid = request(&snapshot, true, &[invalid]);
    let error = server.runs.repair(invalid, 70, &db).unwrap_err();
    assert_eq!(error.to_string(), "invalid or oversized repair messages");
    assert_eq!(db.rows(X), rows);
    assert_eq!(held(&server), before);
}

#[test]
fn repair_is_only_for_an_idle_run_of_this_server() {
    let refused = |server: &mut Server, expected: &str| {
        let snapshot = server.runs.repair_snapshot(X, server.db).unwrap_err();
        assert_eq!(snapshot.to_string(), expected);
        let request = RepairRequest {
            run_id: X.to_owned(),
            apply: true,
            expected_rev: server.db.revision(X),
            expected_revision: 1,
            messages: vec![serde_json::from_value(message("late")).unwrap()],
        };
        let rows = server.db.rows(X);
        let error = server.runs.repair(request, 70, server.db).unwrap_err();
        assert_eq!(error.to_string(), expected);
        assert_eq!(server.db.rows(X), rows);
    };
    let elsewhere = "repair must be sent to the owning host and session";
    for (host, name) in [("h2", "main"), ("h1", "other"), ("", "main")] {
        let db = Db::new();
        db.save(&owned_by(stored_run("x", 7), host, name));
        let (mut server, _) = Server::started(&db, vec![shell(7)]);
        refused(&mut server, elsewhere);
    }
    let db = Db::new();
    let (mut server, _) = Server::started(&db, vec![shell(9)]);
    refused(&mut server, "run is unavailable");
    let mut server = on_x(&db);
    server.append(X, "unsaved");
    let dirty = "capture has uncommitted changes; retry after persistence";
    refused(&mut server, dirty);
    // It has no owner yet.
    let mut server = Server::new(&db, "h1", "main");
    refused(&mut server, elsewhere);
}

#[test]
fn repair_recognizes_messages_captured_live() {
    for source in ["x:w:source", "claude:x:w:source"] {
        let db = Db::new();
        let mut run = stored_run("x", 7);
        run.entries = vec![RunEntry {
            worker_id: Some("w".to_owned()),
            conversation_turn_id: Some("live".to_owned()),
            event_id: Some(format!("message:{}", json!(["live", source]))),
            kind: RunEntryKind::Message,
            ..entry(1, "source")
        }];
        db.save(&run);
        let (mut server, _) = Server::started(&db, vec![agent(7, "x")]);
        let rows = db.rows(X);
        for apply in [false, true] {
            assert_eq!(server.repair(apply, &[message("source")]).added, 0);
        }
        assert_eq!(db.rows(X), rows);
    }
}

/// A title taken from the first prompt is not in the stored header once entries have rows.
#[test]
fn untitled_run_is_repaired_with_its_whole_history() {
    for is_inline in [true, false] {
        for is_held in [true, false] {
            let db = Db::new();
            let mut run = stored_run("x", 7);
            run.revision = 2;
            run.entries = vec![
                RunEntry {
                    kind: RunEntryKind::Prompt,
                    ..entry(1, "fix the parser")
                },
                entry(2, "done"),
            ];
            if !is_held {
                run.outcome = RunOutcome::Completed;
                run.ended_at_ms = Some(30);
            }
            if is_inline {
                let mut write = rows::run_mutation(&run, REV_ABSENT);
                let Mutation::Put { values, .. } = &mut write else {
                    panic!("a new run is a put");
                };
                for (column, value) in values {
                    if column == "payload" {
                        *value = DataValue::Text(serde_json::to_string(&run).unwrap());
                    }
                }
                db.write(vec![write]);
            } else {
                db.save(&run);
            }
            let (mut server, _) = Server::started(&db, vec![shell(7)]);
            assert_eq!(server.runs.held.contains_key(X), is_held);
            for (sources, apply, added) in [
                (&["late"][..], false, 1),
                (&["late"], true, 1),
                (&["late"], true, 0),
                (&["late", "later"], true, 1),
            ] {
                assert_eq!(server.snapshot().run.title, "fix the parser");
                let messages: Vec<_> = sources.iter().map(|source| message(source)).collect();
                assert_eq!(server.repair(apply, &messages).added, added);
            }
            let entries = rows::entries_from_rows(&db.rows(X).1).remove(X).unwrap();
            let texts: Vec<_> = entries.iter().map(|entry| entry.text.as_str()).collect();
            assert_eq!(texts, ["fix the parser", "done", "late", "later"]);
        }
    }
}
