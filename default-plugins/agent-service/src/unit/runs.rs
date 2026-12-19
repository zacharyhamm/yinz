use super::*;
use crate::state::tests::{pane, report, tab};
use project_data::store::Local;
use serde_json::json;
use std::cell::{Cell, RefCell};

type Reply = std::result::Result<DataRows, String>;
type Hook = Box<dyn FnMut(&Db, &FetchRequest, Reply) -> Reply>;
type Commands = Vec<(u32, Option<String>)>;

/// The real store, with small pages and a hook that can change a reply or commit during a read.
struct Db {
    local: Local,
    page: Cell<u32>,
    hook: RefCell<Option<Hook>>,
    reads: Cell<usize>,
}

impl Db {
    fn new() -> Self {
        let local = Local::shared("agent-service");
        local.define_all(&store::shared_defs()).unwrap();
        Self {
            local,
            page: Cell::new(u32::MAX),
            hook: RefCell::default(),
            reads: Cell::new(0),
        }
    }

    fn on_read(&self, hook: impl FnMut(&Db, &FetchRequest, Reply) -> Reply + 'static) {
        *self.hook.borrow_mut() = Some(Box::new(hook));
    }

    fn heal(&self) {
        *self.hook.borrow_mut() = None;
    }

    /// Write as another server would, through its own connection.
    fn write(&self, mutations: Vec<Mutation>) {
        self.local
            .joined(store::SHARED, "other-server")
            .apply(mutations)
            .unwrap();
    }

    /// Every stored column of a run and its entries.
    fn rows(&self, id: &str) -> (DataRows, DataRows) {
        let select = |entity, column| {
            self.local
                .fetch(&FetchRequest::entity(entity).filter(Pred::eq(column, id)))
                .unwrap()
        };
        (
            select(rows::RUN_ENTITY, "uid"),
            select(rows::ENTRY_ENTITY, "run_id"),
        )
    }

    fn revision(&self, id: &str) -> DataRevision {
        let current = self
            .local
            .fetch(&rows::run_revisions_request([id.to_owned()]))
            .unwrap();
        match current.rows.first().map(|row| current.get(row, "rev")) {
            Some(Some(DataValue::Int(revision))) => DataRevision::new(*revision),
            _ => REV_ABSENT,
        }
    }

    fn save(&self, run: &AgentRun) {
        self.write(rows::run_mutations(run, self.revision(&run.id)));
    }

    fn header(&self, id: &str) -> AgentRun {
        read_header(id, &self.local).unwrap().unwrap().0
    }

    fn texts(&self, id: &str) -> Vec<(u64, String)> {
        texts(&load(id, &self.local).unwrap().unwrap().run)
    }
}

impl Backend for Db {
    fn fetch(&self, request: &FetchRequest) -> Reply {
        self.reads.set(self.reads.get() + 1);
        let mut request = request.clone();
        request.limit = request.limit.min(self.page.get());
        let reply = self.local.fetch(&request);
        // Taken out so that a hook can read through this backend.
        let Some(mut hook) = self.hook.borrow_mut().take() else {
            return reply;
        };
        let reply = hook(self, &request, reply);
        *self.hook.borrow_mut() = Some(hook);
        reply
    }

    fn define(&self, def: &EntityDef) -> std::result::Result<DataSchemaInfo, String> {
        self.local.define(def)
    }

    fn count(&self, request: &FetchRequest) -> std::result::Result<u64, String> {
        self.local.count(request)
    }

    fn apply(&self, mutations: Vec<Mutation>) -> std::result::Result<ApplyReport, WriteError> {
        self.local.apply(mutations)
    }

    fn watch(
        &self,
        request: &FetchRequest,
        mode: WatchMode,
    ) -> std::result::Result<DataWatchHandle, String> {
        self.local.watch(request, mode)
    }
}

/// One server's state and runs over the shared store.
struct Server<'a> {
    db: &'a Db,
    name: &'static str,
    state: State,
    runs: Runs,
}

impl<'a> Server<'a> {
    fn new(db: &'a Db, host: &str, name: &'static str) -> Self {
        Self {
            db,
            name,
            state: State::new(HostId::new(host), Vec::new()),
            runs: Runs::default(),
        }
    }

    /// A server that restores its runs with this first view.
    fn started(db: &'a Db, panes: Vec<PaneInfo>) -> (Self, Commands) {
        let mut server = Self::new(db, "h1", "main");
        let effects = server.observe(panes);
        server.runs.restore(&server.state, db).unwrap();
        let commands = server.settle(&effects).unwrap();
        (server, commands)
    }

    fn observe(&mut self, panes: Vec<PaneInfo>) -> Effects {
        let session = SessionInfo {
            name: SessionName::new(self.name),
            is_current_session: true,
            panes: report([(0, panes)]),
            tabs: vec![tab(0, TabId::new(10), true)],
            ..Default::default()
        };
        self.state
            .session_update(Some(session), None, &self.db.local)
            .0
    }

    fn settle(&mut self, effects: &Effects) -> std::result::Result<Commands, String> {
        let (commands, result) = self.runs.settle(&self.state, effects, 99, self.db);
        let commands = commands
            .into_iter()
            .map(|command| match command {
                PluginCommand::SetPaneAgentRun {
                    pane_id: PaneId::Terminal(pane),
                    run_id,
                } => (pane.get(), run_id),
                other => panic!("unexpected command: {other:?}"),
            })
            .collect();
        result.map(|()| commands).map_err(|err| err.to_string())
    }

    fn update(&mut self, panes: Vec<PaneInfo>) -> Commands {
        let effects = self.observe(panes);
        self.settle(&effects).unwrap()
    }

    /// Which pane holds each run.
    fn bound(&self) -> Vec<(u32, &str)> {
        self.runs
            .bindings
            .iter()
            .map(|(pane, binding)| (*pane, binding.run.as_str()))
            .collect()
    }

    fn held(&self, id: &str) -> &Held {
        &self.runs.held[id]
    }

    fn outcome(&self, id: &str) -> (RunOutcome, Option<Pending>) {
        let held = self.held(id);
        assert_eq!(
            held.run.ended_at_ms.is_some(),
            held.run.outcome != RunOutcome::Active
        );
        (held.run.outcome, held.pending)
    }

    /// Record an entry the way event assembly will.
    fn append(&mut self, id: &str, text: &str) -> u64 {
        let held = self.runs.held.get_mut(id).unwrap();
        held.run.revision += 1;
        held.run.entries.push(entry(held.run.revision, text));
        held.mark(Pending::Edit);
        held.run.revision
    }

    fn write(&self, id: &str) -> std::result::Result<ApplyReport, WriteError> {
        self.db.apply(self.runs.pending_writes(id).unwrap())
    }
}

fn entry(revision: u64, text: &str) -> RunEntry {
    RunEntry {
        worker_id: None,
        conversation_turn_id: None,
        tool: None,
        revision,
        event_id: None,
        kind: RunEntryKind::Result,
        text: text.to_owned(),
        created_at_ms: Some(20),
    }
}

fn tool(revision: u64) -> RunEntry {
    RunEntry {
        kind: RunEntryKind::ToolResult,
        event_id: Some(format!("tool-{revision}")),
        ..entry(revision, &format!("output {revision}"))
    }
}

fn texts(run: &AgentRun) -> Vec<(u64, String)> {
    run.entries
        .iter()
        .map(|entry| (entry.revision, entry.text.clone()))
        .collect()
}

/// An active run of `session` in `pane` on server `h1`/`main`, with one entry.
fn stored_run(session: &str, pane: u32) -> AgentRun {
    serde_json::from_value(json!({
        "id": format!("claude:{session}"), "pane_id": pane, "kind": "claude",
        "session_id": session, "host_id": "h1", "yinz_session_name": "main",
        "started_at_ms": 1, "revision": 1, "entries": [entry(1, "original")],
    }))
    .unwrap()
}

fn owned_by(mut run: AgentRun, host: &str, session: &str) -> AgentRun {
    run.host_id = HostId::new(host);
    run.yinz_session_name = SessionName::new(session);
    run
}

fn shell(id: u32) -> PaneInfo {
    pane(TerminalId::new(id), "shell", Some("zsh"))
}

/// A pane whose provider record reports this conversation.
fn agent(id: u32, session: &str) -> PaneInfo {
    record(id, json!({"session_id": session}))
}

fn record(id: u32, fields: serde_json::Value) -> PaneInfo {
    let mut agent = json!({"kind": "claude", "state": "Busy", "source": "Reported"});
    agent
        .as_object_mut()
        .unwrap()
        .extend(fields.as_object().unwrap().clone());
    // The launch command stays a shell's: a changed command would be a rerun of the pane.
    let mut pane = shell(id);
    pane.process.agent = Some(serde_json::from_value(agent).unwrap());
    pane
}

fn hidden(mut pane: PaneInfo) -> PaneInfo {
    pane.focus.is_suppressed = true;
    pane
}

fn set(pane: u32, run: &str) -> (u32, Option<String>) {
    (pane, Some(run.to_owned()))
}

const X: &str = "claude:x";
const Y: &str = "claude:y";
const ADOPTED: (RunOutcome, Option<Pending>) = (RunOutcome::Active, Some(Pending::Adopt));
const UNCHANGED: (RunOutcome, Option<Pending>) = (RunOutcome::Active, None);

#[test]
fn hydration_reads_every_page_and_keeps_only_the_latest_tool() {
    let db = Db::new();
    let mut run = stored_run("x", 7);
    run.revision = 7;
    run.entries.clear();
    let mut writes = rows::run_mutations(&run, REV_ABSENT);
    // Imported rows can be out of order, so the latest tool is not on the last page.
    let order = [
        tool(6),
        entry(1, "first"),
        tool(2),
        tool(4),
        entry(3, "third"),
        tool(5),
        entry(7, "last"),
    ];
    writes.extend(
        order
            .iter()
            .map(|entry| rows::entry_mutation(X, &run.host_id, entry)),
    );
    db.write(writes);
    for page in [1, 2, 3, 1000] {
        db.page.set(page);
        let (server, _) = Server::started(&db, vec![agent(7, "x")]);
        let held = server.held(X);
        assert_eq!(
            texts(&held.run),
            [
                (1, "first".to_owned()),
                (3, "third".to_owned()),
                (6, "output 6".to_owned()),
                (7, "last".to_owned())
            ],
            "page size {page}"
        );
        assert_eq!(held.stored_through, 7);
        for revision in [2, 4, 5, 6] {
            assert_eq!(
                server
                    .runs
                    .recorded_revision(X, &format!("tool-{revision}")),
                Some(revision)
            );
        }
        assert_eq!(server.runs.recorded_revision(X, "tool-3"), None);
        assert_eq!(server.runs.recorded_revision(Y, "tool-2"), None);
        let (base, revision) = server.runs.baseline(X).unwrap();
        assert!(base.entries.is_empty());
        assert_eq!((base.revision, revision), (7, DataRevision::new(1)));
        assert_eq!(server.runs.pending_ids().count(), 0);
    }
}

/// Replace a column in the rows of run X's reply.
fn corrupt(reply: Reply, key: &str, column: &str, value: DataValue) -> Reply {
    let mut rows = reply?;
    let is_x = DataValue::Text(X.to_owned());
    let (key, column) = (rows.column_index(key), rows.column_index(column));
    if let (Some(key), Some(column)) = (key, column) {
        for row in rows.rows.iter_mut().filter(|row| row[key] == is_x) {
            row[column] = value.clone();
        }
    }
    Ok(rows)
}

#[test]
fn unreadable_runs_are_reported_and_never_cached() {
    let payload = |value: serde_json::Value| DataValue::Text(value.to_string());
    let mut renamed = serde_json::to_value(stored_run("x", 7)).unwrap();
    renamed["id"] = json!("claude:other");
    let entry_fault = |column: &'static str, value: DataValue| -> Hook {
        Box::new(move |_, request, reply| {
            if request.entity == rows::ENTRY_ENTITY {
                return corrupt(reply, "run_id", column, value.clone());
            }
            reply
        })
    };
    let header_fault = |value: DataValue| -> Hook {
        Box::new(move |_, _, reply| corrupt(reply, "uid", "payload", value.clone()))
    };
    // The validation read is the only one that selects just the id and revision.
    let validation = |request: &FetchRequest| {
        request.select == ["uid", "rev"]
            && request.filter == rows::run_revisions_request([X.to_owned()]).filter
    };
    let is_entries = |request: &FetchRequest| {
        request.entity == rows::ENTRY_ENTITY
            && request.filter == rows::entries_request([X.to_owned()]).filter
    };
    let faults: Vec<(&str, Hook)> = vec![
        (
            "missing cursor",
            Box::new(move |_, request, reply| {
                let mut page = reply?;
                if is_entries(request) {
                    page.next_cursor = None;
                }
                Ok(page)
            }),
        ),
        (
            "cursor does not advance",
            Box::new(move |_, request, reply| {
                let mut page = reply?;
                if is_entries(request) && request.after_id.is_some() {
                    page.truncated = true;
                    page.next_cursor = request.after_id;
                }
                Ok(page)
            }),
        ),
        (
            "second page fails",
            Box::new(move |_, request, reply| {
                if is_entries(request) && request.after_id.is_some() {
                    return Err("injected".to_owned());
                }
                reply
            }),
        ),
        (
            "other run's entry",
            entry_fault("run_id", DataValue::Text("claude:other".to_owned())),
        ),
        (
            "text revision",
            entry_fault("revision", DataValue::Text("1".to_owned())),
        ),
        ("zero revision", entry_fault("revision", DataValue::Int(0))),
        (
            "revision without a successor",
            entry_fault("revision", DataValue::Int(i64::MAX)),
        ),
        ("missing kind", entry_fault("kind", DataValue::Null)),
        ("integer text", entry_fault("text", DataValue::Int(1))),
        (
            "undecodable header",
            header_fault(payload(json!({"id": X, "pane_id": 7}))),
        ),
        ("mismatched header", header_fault(payload(renamed))),
        (
            "validation fails",
            Box::new(move |_, request, reply| {
                if validation(request) {
                    return Err("injected".to_owned());
                }
                reply
            }),
        ),
        (
            "run disappears",
            Box::new(move |_, request, reply| {
                let mut rows = reply?;
                if validation(request) {
                    rows.rows.clear();
                }
                Ok(rows)
            }),
        ),
        (
            "run changes",
            Box::new(move |db, request, reply| {
                if is_entries(request) && db.revision(X) == DataRevision::new(1) {
                    let mut changed = stored_run("x", 7);
                    changed.revision = 3;
                    changed
                        .entries
                        .extend([entry(2, "second"), entry(3, "third")]);
                    db.save(&changed);
                }
                reply
            }),
        ),
    ];
    for (fault, hook) in faults {
        let db = Db::new();
        db.page.set(1);
        let mut run = stored_run("x", 7);
        run.revision = 2;
        run.entries.push(entry(2, "second"));
        db.save(&run);
        db.save(&stored_run("y", 8));
        *db.hook.borrow_mut() = Some(hook);

        let mut server = Server::new(&db, "h1", "main");
        let panes = || vec![agent(7, "x"), agent(8, "y")];
        let effects = server.observe(panes());
        let error = server
            .runs
            .restore(&server.state, &db)
            .unwrap_err()
            .to_string();
        assert!(error.contains(X), "{fault}: {error}");
        assert_eq!(server.bound(), [(8, Y)], "{fault}");
        if fault == "run changes" {
            // The commit happened once, so the next read is consistent.
            assert_eq!(server.settle(&effects).unwrap(), [set(8, Y), set(7, X)]);
            assert_eq!(server.held(X).run.revision, 3);
            continue;
        }
        // Adoption reads the same run. It fails without recording a lookup.
        let error = server.settle(&effects).unwrap_err();
        assert!(error.contains(X), "{fault}: {error}");
        assert_eq!(server.bound(), [(8, Y)], "{fault}");
        assert!(!server.runs.held.contains_key(X), "{fault}");
        assert!(!server.runs.lookups.contains(&(7, X.to_owned())));

        db.heal();
        assert_eq!(server.update(panes()), [set(7, X)], "{fault}");
        assert_eq!(server.held(X).run.entries, run.entries, "{fault}");
        assert_eq!(server.outcome(Y), UNCHANGED);
    }
}

#[test]
fn entries_above_the_header_are_kept_and_never_renumbered_over() {
    for unknown_kind in [false, true] {
        let db = Db::new();
        let mut run = stored_run("x", 7);
        run.revision = 3;
        run.entries.extend([entry(2, "second"), entry(3, "third")]);
        db.save(&run);
        if unknown_kind {
            db.write(vec![Mutation::update(
                rows::ENTRY_ENTITY,
                Pred::eq("revision", 3),
            )
            .set("kind", "future")
            .build()]);
        }
        // An unguarded adoption left the older header over newer entries.
        run.revision = 1;
        db.write(vec![rows::run_mutation(&run, db.revision(X))]);

        let (mut server, _) = Server::started(&db, vec![agent(7, "x")]);
        assert_eq!(server.outcome(X), UNCHANGED);
        assert_eq!(server.runs.baseline(X).unwrap().0.revision, 1);
        assert_eq!(server.held(X).run.revision, 3);
        assert_eq!(server.held(X).stored_through, 3);
        assert_eq!(server.append(X, "fourth"), 4);
        server.write(X).unwrap();
        assert_eq!(db.header(X).revision, 4);
        let (_, stored) = db.rows(X);
        let revisions: Vec<_> = stored
            .rows
            .iter()
            .map(|row| stored.get(row, "revision").cloned())
            .collect();
        assert_eq!(revisions, [1, 2, 3, 4].map(|n| Some(DataValue::Int(n))));
        let expected: Vec<_> = [(1, "original"), (2, "second"), (3, "third"), (4, "fourth")]
            .into_iter()
            .filter(|(revision, _)| !unknown_kind || *revision != 3)
            .map(|(revision, text)| (revision, text.to_owned()))
            .collect();
        assert_eq!(db.texts(X), expected);
    }
}

#[test]
fn restore_reads_every_header_page_or_binds_nothing() {
    let db = Db::new();
    for (session, pane) in [("x", 7), ("y", 8), ("z", 9)] {
        db.save(&stored_run(session, pane));
    }
    db.page.set(1);
    let panes = || vec![shell(7), shell(8), shell(9)];
    let mut server = Server::new(&db, "h1", "main");
    server.observe(panes());
    db.on_read(|_, request, reply| {
        if request.entity == rows::RUN_ENTITY && request.after_id.is_some() {
            return Err("injected".to_owned());
        }
        reply
    });
    server.runs.restore(&server.state, &db).unwrap_err();
    assert!(server.bound().is_empty());
    db.heal();
    server.runs.restore(&server.state, &db).unwrap();
    assert_eq!(server.bound(), [(7, X), (8, Y), (9, "claude:z")]);
    // Restoring again finds the same rows and changes nothing.
    let held = server.runs.held.clone();
    server.runs.restore(&server.state, &db).unwrap();
    assert_eq!(server.runs.held, held);
    assert_eq!(server.bound(), [(7, X), (8, Y), (9, "claude:z")]);
}

#[test]
fn first_row_for_a_pane_wins_even_when_it_cannot_be_read() {
    for fault in ["none", "entries", "header"] {
        let db = Db::new();
        db.save(&stored_run("x", 7));
        db.save(&stored_run("y", 7));
        let before = db.rows(Y);
        db.on_read(move |_, request, reply| match fault {
            "entries" if request.entity == rows::ENTRY_ENTITY => Err("injected".to_owned()),
            "header" => corrupt(
                reply,
                "uid",
                "payload",
                DataValue::Text(json!({"id": X, "pane_id": 7}).to_string()),
            ),
            _ => reply,
        });
        let mut server = Server::new(&db, "h1", "main");
        server.observe(vec![shell(7)]);
        let restored = server.runs.restore(&server.state, &db);
        assert_eq!(restored.is_ok(), fault == "none");
        let expected: &[(u32, &str)] = if fault == "none" { &[(7, X)] } else { &[] };
        assert_eq!(server.bound(), expected, "{fault}");
        assert_eq!(db.rows(Y), before);
    }
}

#[test]
fn restore_claims_only_this_hosts_and_legacy_runs() {
    let db = Db::new();
    db.save(&owned_by(stored_run("x", 7), "", "main"));
    db.save(&owned_by(stored_run("y", 8), "h2", "main"));
    db.save(&owned_by(stored_run("z", 9), "h1", "other"));
    let before = [db.rows(Y), db.rows("claude:z")];
    let (mut server, commands) = Server::started(&db, vec![agent(7, "x"), shell(8), shell(9)]);
    assert_eq!(commands, [set(7, X)]);
    assert_eq!(server.bound(), [(7, X)]);
    assert_eq!(server.outcome(X), UNCHANGED);
    assert_eq!(server.held(X).run.host_id, HostId::new("h1"));
    assert!(server.runs.baseline(X).unwrap().0.host_id.is_empty());
    assert!(db.header(X).host_id.is_empty());

    server.append(X, "second");
    server.write(X).unwrap();
    assert_eq!(db.header(X).owner(), *server.state.owner());
    let (_, entries) = db.rows(X);
    assert_eq!(
        entries.get(&entries.rows[1], "host_id"),
        Some(&DataValue::Text("h1".to_owned()))
    );
    assert_eq!([db.rows(Y), db.rows("claude:z")], before);
}

#[test]
fn inline_history_is_stored_by_its_first_write() {
    let db = Db::new();
    let mut run = stored_run("x", 7);
    run.revision = 3;
    run.entries = vec![tool(1), entry(2, "second"), tool(3)];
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

    let (mut server, _) = Server::started(&db, vec![agent(7, "x")]);
    assert_eq!(server.held(X).run.entries, run.entries);
    assert_eq!(server.held(X).stored_through, 0);
    assert!(server.runs.baseline(X).unwrap().0.entries.is_empty());
    let mut moved = agent(7, "x");
    moved.process.host = Some("build-box".to_owned());
    server.update(vec![moved]);
    server.write(X).unwrap();
    assert_eq!(db.header(X).host.as_deref(), Some("build-box"));
    assert!(db.header(X).entries.is_empty());
    let (_, entries) = db.rows(X);
    let stored = rows::entries_from_rows(&entries).remove(X).unwrap();
    assert_eq!(stored, run.entries);
    assert_eq!(
        db.texts(X),
        [(2, "second".to_owned()), (3, "output 3".to_owned())]
    );
}

#[test]
fn adopting_a_dirty_run_keeps_its_unsaved_history_and_base() {
    for pane_lost in [false, true] {
        let db = Db::new();
        db.save(&stored_run("x", 7));
        let (mut server, _) = Server::started(&db, vec![agent(7, "x")]);
        server.append(X, "unsaved");
        let baseline = {
            let (base, revision) = server.runs.baseline(X).unwrap();
            (base.clone(), revision)
        };
        // Another server writes first, so this one is refused.
        let mut other = owned_by(stored_run("x", 3), "h2", "other");
        other.revision = 2;
        other.entries.push(entry(2, "theirs"));
        db.save(&other);
        let stored = db.rows(X);
        assert!(server.write(X).unwrap_err().is_conflict());

        if pane_lost {
            server.update(vec![shell(9)]);
            assert_eq!(
                server.outcome(X),
                (RunOutcome::Closed, Some(Pending::Release))
            );
        }
        let mut commands = server.update(vec![shell(7), agent(8, "x")]);
        assert_eq!(commands.pop(), Some(set(8, X)));
        assert_eq!(server.bound(), [(8, X)]);
        assert_eq!(server.outcome(X), ADOPTED);
        assert_eq!(
            server.runs.baseline(X),
            Some((&baseline.0, baseline.1)),
            "adoption keeps the revision its author read"
        );
        assert_eq!(
            texts(&server.held(X).run),
            [(1, "original".to_owned()), (2, "unsaved".to_owned())]
        );
        assert!(server.write(X).unwrap_err().is_conflict());
        assert_eq!(db.rows(X), stored);

        // Losing the pane again does not turn the unsaved adoption into a release.
        server.update(vec![shell(7)]);
        assert_eq!(
            server.outcome(X),
            (RunOutcome::Closed, Some(Pending::Adopt))
        );
    }
}

#[test]
fn named_pane_keeps_its_run_from_panes_that_were_already_on_it() {
    for (named, other) in [(2, 1), (1, 2)] {
        for suppressed in [false, true] {
            let db = Db::new();
            db.save(&stored_run("x", named));
            let first = if suppressed {
                hidden(agent(other, "x"))
            } else {
                agent(other, "x")
            };
            let (mut server, commands) = Server::started(&db, vec![agent(named, "x"), first]);
            assert_eq!(commands, [set(named, X)]);
            for _ in 0..2 {
                let both = vec![agent(named, "x"), agent(other, "x")];
                assert_eq!(server.update(both), []);
                assert_eq!(server.bound(), [(named, X)]);
                assert_eq!(server.outcome(X), UNCHANGED);
            }
            assert_eq!(server.update(vec![agent(named, "x")]), []);
            assert_eq!(server.outcome(X), UNCHANGED);

            // A pane that arrives later takes the run, and the earlier ones do not take it back.
            let all = || vec![agent(named, "x"), agent(other, "x"), agent(3, "x")];
            server.yield_again(named, other);
            assert_eq!(server.update(all()), [(named, None), set(3, X)]);
            assert_eq!(server.update(all()), []);
            assert_eq!(server.bound(), [(3, X)]);
            assert_eq!(server.outcome(X), ADOPTED);
        }

        // The pane that waited takes over when the named pane closes.
        let db = Db::new();
        db.save(&stored_run("x", named));
        let panes = vec![agent(named, "x"), agent(other, "x")];
        let (mut server, _) = Server::started(&db, panes);
        assert_eq!(server.update(vec![agent(other, "x")]), [set(other, X)]);
        assert_eq!(server.outcome(X), ADOPTED);
    }
}

impl Server<'_> {
    /// Start over with both panes on X and the named one holding it.
    fn yield_again(&mut self, named: u32, other: u32) {
        let (server, commands) =
            Server::started(self.db, vec![agent(named, "x"), agent(other, "x")]);
        assert_eq!(commands, [set(named, X)]);
        self.state = server.state;
        self.runs = server.runs;
    }
}

#[test]
fn panes_that_arrive_together_wait_for_the_one_that_took_the_run() {
    let db = Db::new();
    db.save(&owned_by(stored_run("x", 5), "h2", "other"));
    let mut server = Server::new(&db, "h1", "main");
    let panes = |ids: &[u32]| ids.iter().map(|id| agent(*id, "x")).collect::<Vec<_>>();
    assert_eq!(server.update(panes(&[1, 2, 3])), [set(1, X)]);
    assert_eq!(server.update(panes(&[1, 2, 3])), []);
    assert_eq!(server.update(panes(&[2, 3])), [set(2, X)]);
    assert_eq!(server.outcome(X), ADOPTED);
    assert_eq!(server.update(panes(&[3])), [set(3, X)]);
    assert_eq!(server.outcome(X), ADOPTED);
}

/// Runs X and Y are stored in panes 1 and 2. Whatever the three panes turn out to hold, a run
/// that some agent is on must end up there, whether its record is early or late.
#[test]
fn every_placement_of_restored_runs_settles_on_a_pane_that_is_on_the_run() {
    type Place = (&'static str, fn(u32) -> PaneInfo);
    let places: [Place; 4] = [
        ("", shell),
        (X, |id| agent(id, "x")),
        (Y, |id| agent(id, "y")),
        (X, |id| hidden(agent(id, "x"))),
    ];
    let db = Db::new();
    db.save(&stored_run("x", 1));
    db.save(&stored_run("y", 2));
    for case in 0..places.len().pow(3) {
        let place = |id: u32| places[case / places.len().pow(id - 1) % places.len()];
        let panes = || (1..=3).map(|id| place(id).1(id)).collect::<Vec<_>>();
        for late in [false, true] {
            let first = if late {
                (1..=3).map(shell).collect()
            } else {
                panes()
            };
            let (mut server, mut commands) = Server::started(&db, first);
            if late {
                assert_eq!(commands, []);
                commands = server.update(panes());
            }
            let layout = [1, 2, 3].map(|id| place(id).0);
            for (pane, run) in commands {
                assert!(
                    run.is_none_or(|run| run == place(pane).0),
                    "{layout:?} published another agent's run to pane {pane}"
                );
            }
            for run in [X, Y].into_iter().filter(|run| layout.contains(run)) {
                let holder = server.bound().into_iter().find(|(_, held)| *held == run);
                let (holder, _) = holder.unwrap_or_else(|| panic!("{layout:?} lost {run}"));
                assert_eq!(place(holder).0, run, "{layout:?}, late: {late}");
                assert_eq!(server.outcome(run).0, RunOutcome::Active);
            }
            let before = server.runs.held.clone();
            assert_eq!(server.update(panes()), [], "{layout:?}, late: {late}");
            assert_eq!(server.runs.held, before);
        }
    }
}

#[test]
fn shell_in_the_named_pane_gives_the_run_to_the_pane_that_resumed_it() {
    for (named, real) in [(2, 1), (1, 2)] {
        for suppressed in [false, true] {
            let db = Db::new();
            db.save(&stored_run("x", named));
            let resumed = || {
                if suppressed {
                    hidden(agent(real, "x"))
                } else {
                    agent(real, "x")
                }
            };
            let (mut server, commands) =
                Server::started(&db, vec![shell(0), shell(named), resumed()]);
            assert_eq!(commands, [set(real, X)]);
            assert_eq!(server.bound(), [(real, X)]);
            assert_eq!(server.outcome(X), ADOPTED);
            assert_eq!(server.held(X).run.pane_id, real);
            assert_eq!(server.update(vec![shell(0), resumed()]), []);
            assert_eq!(server.outcome(X), ADOPTED);
            server.update(vec![shell(0)]);
            assert_eq!(
                server.outcome(X),
                (RunOutcome::Closed, Some(Pending::Adopt))
            );
        }
    }
}

#[test]
fn named_pane_on_another_run_adopts_its_own() {
    for (named, real) in [(2, 1), (1, 2)] {
        // With `stale`, the host carried the restored run id into the pane's new session.
        for stale in [false, true] {
            for swapped in [false, true] {
                let db = Db::new();
                db.save(&stored_run("x", named));
                let mut own = stored_run("y", if swapped { real } else { 50 });
                if !swapped {
                    own.ended_at_ms = Some(5);
                    own.outcome = RunOutcome::Closed;
                }
                db.save(&own);
                let other = if stale {
                    record(named, json!({"session_id": "y", "run_id": X}))
                } else {
                    agent(named, "y")
                };
                let panes = || vec![other.clone(), agent(real, "x")];
                let (mut server, mut commands) = Server::started(&db, panes());
                if stale {
                    assert_eq!(commands.remove(0), (named, None));
                }
                commands.sort();
                let mut expected = vec![set(named, Y), set(real, X)];
                expected.sort();
                assert_eq!(commands, expected, "stale: {stale}; swapped: {swapped}");
                let mut bound = server.bound();
                bound.sort_by_key(|(_, run)| *run);
                assert_eq!(bound, [(real, X), (named, Y)]);
                assert_eq!([server.outcome(X), server.outcome(Y)], [ADOPTED; 2]);
                let published = vec![
                    record(named, json!({"session_id": "y", "run_id": Y})),
                    record(real, json!({"session_id": "x", "run_id": X})),
                ];
                assert_eq!(server.update(published), []);
            }
        }
    }
}

#[test]
fn restored_run_without_an_agent_stays_with_its_row_until_the_pane_adopts_its_own() {
    let db = Db::new();
    db.save(&stored_run("x", 2));
    let (mut server, commands) = Server::started(&db, vec![agent(2, "y"), shell(3)]);
    assert_eq!(commands, []);
    assert_eq!(server.bound(), [(2, X)]);
    assert_eq!(server.outcome(X), UNCHANGED);

    // A failed read of its own run also keeps the binding.
    db.save(&stored_run("y", 50));
    db.on_read(|_, request, reply| {
        if request.entity == rows::ENTRY_ENTITY {
            return Err("injected".to_owned());
        }
        reply
    });
    let effects = server.observe(vec![agent(2, "y"), shell(3)]);
    server.settle(&effects).unwrap_err();
    assert_eq!(server.bound(), [(2, X)]);
    assert_eq!(server.outcome(X), UNCHANGED);
    db.heal();

    assert_eq!(server.update(vec![agent(2, "y"), shell(3)]), [set(2, Y)]);
    assert_eq!(
        server.outcome(X),
        (RunOutcome::Replaced, Some(Pending::Edit))
    );
    let panes = vec![agent(2, "y"), agent(3, "x")];
    assert_eq!(server.update(panes), [set(3, X)]);
    assert_eq!(server.bound(), [(2, Y), (3, X)]);
    assert_eq!(server.outcome(X), ADOPTED);
}

#[test]
fn provider_records_that_arrive_later_decide_the_restored_binding() {
    // Each step is the pair of panes 1 and 2; the row names pane 2.
    let on = |id| agent(id, "x");
    type Steps = Vec<(Vec<PaneInfo>, Commands, u32)>;
    let cases: Vec<(&str, Steps)> = vec![
        ("named", vec![(vec![shell(1), on(2)], vec![set(2, X)], 2)]),
        ("other", vec![(vec![on(1), shell(2)], vec![set(1, X)], 1)]),
        ("together", vec![(vec![on(1), on(2)], vec![set(2, X)], 2)]),
        (
            "other first",
            vec![
                (vec![on(1), shell(2)], vec![set(1, X)], 1),
                (vec![on(1), on(2)], vec![(1, None), set(2, X)], 2),
            ],
        ),
    ];
    for (case, steps) in cases {
        let db = Db::new();
        db.save(&stored_run("x", 2));
        let (mut server, commands) = Server::started(&db, vec![shell(1), shell(2)]);
        assert_eq!(commands, [], "{case}");
        assert_eq!(server.bound(), [(2, X)]);
        for (panes, commands, holder) in steps {
            assert_eq!(server.update(panes.clone()), commands, "{case}");
            assert_eq!(server.bound(), [(holder, X)], "{case}");
            let before = server.held(X).clone();
            assert_eq!(server.update(panes), [], "{case}");
            assert_eq!(server.bound(), [(holder, X)], "{case}");
            assert_eq!(*server.held(X), before, "{case}");
        }
    }
}

#[test]
fn confirmed_pane_that_changes_session_gives_up_the_run() {
    let db = Db::new();
    db.save(&stored_run("x", 2));
    let (mut server, commands) = Server::started(&db, vec![agent(1, "x"), agent(2, "x")]);
    assert_eq!(commands, [set(2, X)]);
    // The host keeps the run id it was given when the agent reports a new session.
    let changed = record(2, json!({"session_id": "new", "run_id": X}));
    assert_eq!(
        server.update(vec![agent(1, "x"), changed]),
        [(2, None), set(1, X)]
    );
    assert_eq!(server.bound(), [(1, X)]);
    assert_eq!(server.outcome(X), ADOPTED);
}

#[test]
fn unreadable_record_defers_the_decision_on_a_restored_run() {
    let db = Db::new();
    db.save(&stored_run("x", 2));
    db.save(&owned_by(stored_run("other", 4), "h2", "other"));
    let (mut server, _) = Server::started(&db, vec![shell(1), shell(2)]);
    // Pane 2's record names an unheld run, which must be read to know what its agent is on.
    let panes = || {
        vec![
            agent(1, "x"),
            record(2, json!({"session_id": "x", "run_id": "claude:other"})),
        ]
    };
    db.on_read(|_, _, _| Err("injected".to_owned()));
    let effects = server.observe(panes());
    server.settle(&effects).unwrap_err();
    assert_eq!(server.bound(), [(2, X)]);
    assert_eq!(server.outcome(X), UNCHANGED);
    db.heal();
    assert_eq!(server.update(panes()), [set(2, X)]);
    assert_eq!(server.outcome(X), UNCHANGED);
}

#[test]
fn run_read_only_for_comparison_is_not_held() {
    let db = Db::new();
    let foreign = owned_by(stored_run("x", 4), "h2", "other");
    db.save(&foreign);
    let before = db.rows(X);
    let panes = || vec![record(2, json!({"session_id": "new", "run_id": X}))];
    let (mut server, commands) = Server::started(&db, panes());
    assert_eq!(commands, []);
    assert!(server.runs.held.is_empty());
    // A rename takes over every held run, so it must not find this one.
    server.name = "renamed";
    assert_eq!(server.update(panes()), []);
    assert!(server.runs.held.is_empty());
    assert_eq!(server.runs.pending_ids().count(), 0);
    assert_eq!(db.rows(X), before);

    // A run of another kind is rejected too, even without a session to compare.
    let codex = record(2, json!({"kind": "codex", "run_id": X}));
    assert_eq!(server.update(vec![codex]), []);
    assert!(server.runs.held.is_empty());
}

#[test]
fn exited_agent_ends_an_unconfirmed_run_only_if_it_was_on_it() {
    let exited = |session: &str| record(2, json!({"session_id": session, "state": "Exited"}));
    for real_pane in [true, false] {
        let db = Db::new();
        db.save(&stored_run("x", 2));
        let mut panes = vec![exited("y")];
        if real_pane {
            panes.push(hidden(agent(1, "x")));
        }
        let (server, commands) = Server::started(&db, panes);
        if real_pane {
            assert_eq!(commands, [set(1, X)]);
            assert_eq!(server.bound(), [(1, X)]);
            assert_eq!(server.outcome(X), ADOPTED);
        } else {
            assert_eq!(commands, []);
            assert_eq!(server.bound(), [(2, X)]);
            assert_eq!(server.outcome(X), UNCHANGED);
        }
    }
    let db = Db::new();
    db.save(&stored_run("x", 2));
    let (server, commands) = Server::started(&db, vec![exited("x"), shell(1)]);
    assert_eq!(commands, []);
    assert_eq!(server.bound(), []);
    assert_eq!(server.outcome(X), (RunOutcome::Closed, Some(Pending::Edit)));
}

#[test]
fn closing_the_named_pane_does_not_end_a_run_in_a_suppressed_pane() {
    let db = Db::new();
    db.save(&stored_run("x", 2));
    let (mut server, _) = Server::started(&db, vec![hidden(agent(1, "x")), agent(2, "x")]);
    assert_eq!(server.bound(), [(2, X)]);
    assert_eq!(server.update(vec![hidden(agent(1, "x"))]), [set(1, X)]);
    assert_eq!(server.outcome(X), ADOPTED);
}

#[test]
fn rerunning_the_named_pane_does_not_end_a_run_in_a_suppressed_pane() {
    for change in [PaneChange::CommandReleased, PaneChange::Replaced] {
        let db = Db::new();
        db.save(&stored_run("x", 2));
        let (mut server, _) = Server::started(&db, vec![hidden(agent(1, "x")), agent(2, "x")]);
        let effects = Effects {
            panes: vec![(TerminalId::new(2), change)],
            ..Default::default()
        };
        assert_eq!(server.settle(&effects).unwrap(), [(2, None), set(1, X)]);
        assert_eq!(server.bound(), [(1, X)]);
        assert_eq!(server.outcome(X), ADOPTED);
    }
}

#[test]
fn run_location_follows_only_a_pane_that_is_on_the_run() {
    let db = Db::new();
    db.save(&stored_run("x", 7));
    let remote = |mut pane: PaneInfo| {
        pane.process.host = Some("build-box".to_owned());
        pane
    };
    let (mut server, _) = Server::started(&db, vec![remote(shell(7))]);
    assert_eq!(server.outcome(X), UNCHANGED);
    assert_eq!(server.held(X).run.host, None);

    // The pane's cwd is unknown throughout.
    assert_eq!(server.update(vec![remote(agent(7, "x"))]), [set(7, X)]);
    assert_eq!(server.held(X).run.host.as_deref(), Some("build-box"));
    assert_eq!(server.outcome(X), (RunOutcome::Active, Some(Pending::Edit)));
    let mut sandboxed = agent(7, "x");
    sandboxed.process.target = PaneTarget::Bubblewrap {
        root: "/checkout".into(),
    };
    assert_eq!(server.update(vec![sandboxed]), []);
    let run = &server.held(X).run;
    assert_eq!(run.host, None);
    assert_eq!(run.bubblewrap.as_deref(), Some("/checkout"));
}

#[test]
fn moved_run_stays_open_when_its_old_pane_closes() {
    let db = Db::new();
    db.save(&stored_run("x", 7));
    let (mut server, _) = Server::started(&db, vec![agent(7, "x")]);
    let both = || vec![agent(7, "x"), agent(8, "x")];
    assert_eq!(server.update(both()), [(7, None), set(8, X)]);
    assert_eq!(server.update(both()), []);
    assert_eq!(server.update(vec![agent(8, "x")]), []);
    assert_eq!(server.bound(), [(8, X)]);
    assert_eq!(server.outcome(X), ADOPTED);
}

#[test]
fn former_holder_takes_the_run_back_when_the_new_holder_closes() {
    let db = Db::new();
    db.save(&stored_run("x", 7));
    let on = |ids: &[u32]| ids.iter().map(|id| agent(*id, "x")).collect::<Vec<_>>();
    let (mut server, _) = Server::started(&db, on(&[7]));
    assert_eq!(server.update(on(&[7, 8])), [(7, None), set(8, X)]);
    assert_eq!(server.update(on(&[7])), [set(7, X)]);
    assert_eq!(server.bound(), [(7, X)]);
    assert_eq!(server.outcome(X), ADOPTED);
    assert_eq!(server.update(on(&[7])), []);

    // Every former holder waits, and only one takes the run.
    assert_eq!(server.update(on(&[7, 8])), [(7, None), set(8, X)]);
    assert_eq!(server.update(on(&[7, 8, 9])), [(8, None), set(9, X)]);
    assert_eq!(server.update(on(&[7, 8, 9])), []);
    assert_eq!(server.update(on(&[7, 8])), [set(7, X)]);
    assert_eq!(server.update(on(&[7, 8])), []);
    assert_eq!(server.bound(), [(7, X)]);
    assert_eq!(server.outcome(X), ADOPTED);
}

#[test]
fn former_holder_that_left_the_run_does_not_take_it_back() {
    for change in [PaneChange::CommandReleased, PaneChange::Replaced] {
        let db = Db::new();
        db.save(&stored_run("x", 7));
        let (mut server, _) = Server::started(&db, vec![agent(7, "x")]);
        server.update(vec![agent(7, "x"), agent(8, "x")]);
        // The record of the agent that ended still names the conversation.
        let effects = Effects {
            panes: vec![(TerminalId::new(7), change)],
            ..Default::default()
        };
        assert_eq!(server.settle(&effects).unwrap(), []);
        assert_eq!(server.bound(), [(8, X)]);
        assert_eq!(server.update(vec![agent(7, "x")]), []);
        assert_eq!(server.bound(), []);
        assert_eq!(
            server.outcome(X),
            (RunOutcome::Closed, Some(Pending::Adopt))
        );
    }

    // A former holder on another conversation adopts that one instead.
    let db = Db::new();
    db.save(&stored_run("x", 7));
    db.save(&owned_by(stored_run("y", 3), "h2", "other"));
    let (mut server, _) = Server::started(&db, vec![agent(7, "x")]);
    server.update(vec![agent(7, "x"), agent(8, "x")]);
    assert_eq!(server.update(vec![agent(7, "y")]), [set(7, Y)]);
    assert_eq!(server.bound(), [(7, Y)]);
    assert_eq!(server.outcome(X).0, RunOutcome::Closed);
}

/// A store in which X, Y and Z belong to another server.
fn foreign_runs() -> Db {
    let db = Db::new();
    for session in ["x", "y", "z"] {
        db.save(&owned_by(stored_run(session, 3), "h2", "other"));
    }
    db
}

#[test]
fn displaced_pane_adopts_the_run_its_agent_is_on_in_the_same_settle() {
    for new in [5, 8] {
        for together in [false, true] {
            let db = foreign_runs();
            let mut server = Server::new(&db, "h1", "main");
            assert_eq!(server.update(vec![agent(7, "x")]), [set(7, X)]);
            if !together {
                // Only an event or another pane ends the binding.
                assert_eq!(server.update(vec![agent(7, "y")]), []);
                assert_eq!(server.bound(), [(7, X)]);
            }
            let panes = || vec![agent(7, "y"), agent(new, "x")];
            assert_eq!(
                server.update(panes()),
                [(7, None), set(new, X), set(7, Y)],
                "new pane: {new}; together: {together}"
            );
            let mut bound = vec![(7, Y), (new, X)];
            bound.sort_unstable();
            assert_eq!(server.bound(), bound);
            assert_eq!([server.outcome(X), server.outcome(Y)], [ADOPTED; 2]);
            assert_eq!(server.update(panes()), []);
        }
    }
}

#[test]
fn each_pane_in_a_chain_of_displaced_panes_adopts_its_run_in_the_same_settle() {
    let db = foreign_runs();
    let mut server = Server::new(&db, "h1", "main");
    server.update(vec![agent(1, "x"), agent(2, "y")]);
    assert_eq!(server.bound(), [(1, X), (2, Y)]);
    let panes = || vec![agent(1, "y"), agent(2, "z"), agent(3, "x")];
    assert_eq!(
        server.update(panes()),
        [
            (1, None),
            set(3, X),
            (2, None),
            set(1, Y),
            set(2, "claude:z")
        ]
    );
    assert_eq!(server.bound(), [(1, Y), (2, "claude:z"), (3, X)]);
    assert_eq!(server.update(panes()), []);

    // Panes 1 and 2 have each other's runs, and only one of them can get its own.
    let db = foreign_runs();
    let mut server = Server::new(&db, "h1", "main");
    server.update(vec![agent(1, "x"), agent(2, "y")]);
    let panes = || vec![agent(1, "y"), agent(2, "x"), agent(3, "x")];
    assert_eq!(
        server.update(panes()),
        [(1, None), set(3, X), (2, None), set(1, Y)]
    );
    assert_eq!(server.update(panes()), []);
    assert_eq!(server.bound(), [(1, Y), (3, X)]);
    assert_eq!(
        server.update(vec![agent(1, "y"), agent(2, "x")]),
        [set(2, X)]
    );
}

#[test]
fn displaced_pane_waits_for_a_run_that_was_bound_while_its_agent_was_on_it() {
    // Pane 8 takes X while 7 is on it too, then 7 loses Y to pane 9, in the same settle or later.
    for together in [true, false] {
        let db = foreign_runs();
        let mut server = Server::new(&db, "h1", "main");
        assert_eq!(server.update(vec![agent(7, "y")]), [set(7, Y)]);
        let panes = || vec![agent(7, "x"), agent(8, "x"), agent(9, "y")];
        let mut commands = Vec::new();
        if !together {
            commands.extend(server.update(panes()[..2].to_vec()));
        }
        commands.extend(server.update(panes()));
        assert_eq!(commands, [set(8, X), (7, None), set(9, Y)]);
        for _ in 0..2 {
            assert_eq!(server.update(panes()), [], "together: {together}");
            assert_eq!(server.bound(), [(8, X), (9, Y)]);
        }
        // It takes the run when its holder closes.
        assert_eq!(
            server.update(vec![agent(7, "x"), agent(9, "y")]),
            [set(7, X)]
        );
        assert_eq!(server.outcome(X), ADOPTED);
    }
}

#[test]
fn displaced_pane_that_is_suppressed_adopts_when_it_is_shown() {
    let db = foreign_runs();
    let mut server = Server::new(&db, "h1", "main");
    server.update(vec![agent(7, "x")]);
    let panes = vec![hidden(agent(7, "y")), agent(8, "x")];
    assert_eq!(server.update(panes), [(7, None), set(8, X)]);
    assert_eq!(
        server.update(vec![agent(7, "y"), agent(8, "x")]),
        [set(7, Y)]
    );
}

#[test]
fn displaced_pane_retries_a_failed_read_of_its_own_run() {
    let db = foreign_runs();
    let mut server = Server::new(&db, "h1", "main");
    server.update(vec![agent(7, "x")]);
    let panes = || vec![agent(7, "y"), agent(8, "x")];
    db.on_read(|_, _, _| Err("injected".to_owned()));
    let effects = server.observe(panes());
    let error = server.settle(&effects).unwrap_err();
    assert_eq!(error.matches("injected").count(), 1, "{error}");
    assert_eq!(server.bound(), [(8, X)]);
    db.heal();
    assert_eq!(server.update(panes()), [set(7, Y)]);
    assert_eq!(server.bound(), [(7, Y), (8, X)]);
}

/// Whatever the panes held before, one settle does all the work a view calls for: the same view
/// again changes nothing.
fn every_change_of_view_is_complete_after_one_settle(db: &Db) {
    let places: [fn(u32) -> PaneInfo; 4] = [
        shell,
        |id| agent(id, "x"),
        |id| agent(id, "y"),
        |id| hidden(agent(id, "x")),
    ];
    let layouts = places.len().pow(3);
    let view = |case: usize| -> Vec<PaneInfo> {
        (1..=3)
            .map(|id| places[case / places.len().pow(id - 1) % places.len()](id))
            .collect()
    };
    for case in 0..layouts * layouts {
        let (before, after) = (case / layouts, case % layouts);
        let (mut server, _) = Server::started(db, view(before));
        server.update(view(after));
        let bindings = server.runs.bindings.clone();
        let held = server.runs.held.clone();
        assert_eq!(server.update(view(after)), [], "{before} to {after}");
        assert_eq!(server.runs.bindings, bindings, "{before} to {after}");
        assert_eq!(server.runs.held, held, "{before} to {after}");
    }
}

#[test]
fn every_change_of_view_with_adopted_runs_is_complete_after_one_settle() {
    every_change_of_view_is_complete_after_one_settle(&foreign_runs());
}

#[test]
fn every_change_of_view_with_restored_runs_is_complete_after_one_settle() {
    let db = Db::new();
    db.save(&stored_run("x", 1));
    db.save(&stored_run("y", 2));
    every_change_of_view_is_complete_after_one_settle(&db);
}

#[test]
fn rerun_pane_adopts_its_new_agents_run_in_the_same_settle() {
    for unrelated in [false, true] {
        let db = Db::new();
        for session in ["x", "y"] {
            db.save(&owned_by(stored_run(session, 3), "h2", "other"));
        }
        if unrelated {
            db.save(&stored_run("z", 9));
        }
        let (mut server, commands) = Server::started(&db, vec![agent(7, "x"), shell(9)]);
        assert_eq!(commands, [set(7, X)]);

        let mut rerun = agent(7, "y");
        rerun.process.terminal_command = Some("claude".to_owned());
        let effects = server.observe(vec![rerun.clone(), shell(9)]);
        assert!(effects
            .panes
            .contains(&(TerminalId::new(7), PaneChange::Replaced)));
        assert_eq!(
            server.settle(&effects).unwrap(),
            [(7, None), set(7, Y)],
            "unrelated restored binding: {unrelated}"
        );
        let mut bound = vec![(7, Y)];
        bound.extend(unrelated.then_some((9, "claude:z")));
        assert_eq!(server.bound(), bound);
        assert_eq!(
            server.outcome(X),
            (RunOutcome::Replaced, Some(Pending::Adopt))
        );
        assert_eq!(server.outcome(Y), ADOPTED);
        assert_eq!(server.update(vec![rerun, shell(9)]), []);
    }
}

#[test]
fn ended_agents_close_their_run_and_do_not_adopt_it_again() {
    for change in [
        PaneChange::CommandReleased,
        PaneChange::Replaced,
        PaneChange::Exited,
    ] {
        let db = Db::new();
        db.save(&stored_run("x", 7));
        let (mut server, _) = Server::started(&db, vec![agent(7, "x")]);
        let (outcome, effects) = match change {
            // The host's exit record closes the run; the effect alone does not.
            PaneChange::Exited => {
                let held = |state: &str| {
                    let fields = json!({"session_id": "x", "run_id": X, "state": state});
                    let mut pane = record(7, fields);
                    pane.process.is_held = true;
                    pane
                };
                assert_eq!(server.update(vec![held("Busy")]), []);
                assert_eq!(server.outcome(X), UNCHANGED);
                (RunOutcome::Closed, server.observe(vec![held("Exited")]))
            },
            change => {
                let outcome = match change {
                    PaneChange::Replaced => RunOutcome::Replaced,
                    _ => RunOutcome::Closed,
                };
                let panes = vec![(TerminalId::new(7), change)];
                (
                    outcome,
                    Effects {
                        panes,
                        ..Default::default()
                    },
                )
            },
        };
        assert_eq!(server.settle(&effects).unwrap(), [(7, None)]);
        assert_eq!(server.outcome(X), (outcome, Some(Pending::Edit)));
        // The host's record can still name the run.
        assert_eq!(server.update(vec![agent(7, "x")]), []);
        assert_eq!(server.bound(), []);
        // Another pane is not affected by this pane's history.
        assert_eq!(
            server.update(vec![agent(7, "x"), agent(8, "x")]),
            [set(8, X)]
        );
    }
}

#[test]
fn release_after_an_unsaved_rename_closes_this_servers_row() {
    for stored_host in ["h1", ""] {
        for together in [true, false] {
            let db = Db::new();
            db.save(&owned_by(stored_run("x", 7), stored_host, "main"));
            let (mut server, _) = Server::started(&db, vec![agent(7, "x"), shell(8)]);
            server.append(X, "unsaved");
            server.name = "renamed";
            if !together {
                server.update(vec![agent(7, "x"), shell(8)]);
                assert_eq!(server.outcome(X), (RunOutcome::Active, Some(Pending::Edit)));
                // This batch is never applied, as if its write had failed.
                assert!(server.runs.pending_writes(X).is_some());
            }
            server.update(vec![shell(8)]);
            assert_eq!(
                server.outcome(X),
                (RunOutcome::Closed, Some(Pending::Release))
            );
            assert_eq!(
                server.runs.baseline(X).unwrap().0.owner(),
                Owner::new(HostId::new(stored_host), SessionName::new("main"))
            );
            server.write(X).unwrap();
            let closed = db.header(X);
            assert_eq!(closed.owner(), *server.state.owner());
            assert_eq!(closed.owner().yinz_session_name.as_str(), "renamed");
            assert_eq!(
                (closed.outcome, closed.ended_at_ms),
                (RunOutcome::Closed, Some(99))
            );
            assert_eq!(db.texts(X).len(), 2);
            assert!(server.write(X).unwrap_err().is_conflict());
        }
    }
}

#[test]
fn rename_after_a_release_keeps_it_a_release() {
    let db = Db::new();
    db.save(&stored_run("x", 7));
    let (mut server, _) = Server::started(&db, vec![agent(7, "x"), shell(8)]);
    server.update(vec![shell(8)]);
    server.name = "renamed";
    server.update(vec![shell(8)]);
    assert_eq!(
        server.outcome(X),
        (RunOutcome::Closed, Some(Pending::Release))
    );
    server.write(X).unwrap();
    assert_eq!(db.header(X).owner(), *server.state.owner());
    assert_eq!(db.header(X).outcome, RunOutcome::Closed);
}

#[test]
fn nothing_happens_before_the_session_name_is_known() {
    let db = Db::new();
    db.save(&owned_by(stored_run("x", 3), "h2", "other"));
    let before = db.rows(X);
    let mut server = Server::new(&db, "h1", "main");
    server.state.stage_panes(report([(0, vec![agent(7, "x")])]));
    let effects = server.state.settle_tabs(&[tab(0, TabId::new(10), true)]);
    assert!(server.state.snapshot().panes.is_some());
    server.runs.restore(&server.state, &db).unwrap();
    assert_eq!(server.settle(&effects).unwrap(), []);
    assert_eq!(db.reads.get(), 0);
    assert!(server.runs.held.is_empty() && server.runs.lookups.is_empty());
    assert_eq!(db.rows(X), before);

    assert_eq!(server.update(vec![agent(7, "x")]), [set(7, X)]);
    assert_eq!(server.outcome(X), ADOPTED);
}

#[test]
fn obsolete_release_leaves_the_destination_unchanged() {
    let db = Db::new();
    db.save(&stored_run("x", 7));
    let (mut source, _) = Server::started(&db, vec![agent(7, "x"), shell(8)]);
    source.append(X, "source");

    let mut destination = Server::new(&db, "h2", "main");
    assert_eq!(destination.update(vec![agent(3, "x")]), [set(3, X)]);
    destination.append(X, "destination");
    destination.write(X).unwrap();
    let before = db.rows(X);

    source.update(vec![shell(8)]);
    assert_eq!(
        source.outcome(X),
        (RunOutcome::Closed, Some(Pending::Release))
    );
    assert!(source.write(X).unwrap_err().is_conflict());
    assert_eq!(db.rows(X), before);
    assert_eq!(db.header(X).owner(), *destination.state.owner());
    assert_eq!(source.runs.pending_ids().collect::<Vec<_>>(), [X]);
    assert_eq!(source.held(X).run.entries[1], entry(2, "source"));
}

#[test]
fn unsaved_adoption_cannot_close_a_run_that_returned_to_its_source() {
    let db = Db::new();
    db.save(&stored_run("x", 7));
    let (mut source, _) = Server::started(&db, vec![agent(7, "x")]);
    let mut destination = Server::new(&db, "h1", "destination");
    destination.update(vec![agent(3, "x"), shell(4)]);
    destination.append(X, "destination");
    destination.update(vec![shell(4)]);

    source.append(X, "source");
    source.write(X).unwrap();
    let before = db.rows(X);
    assert!(destination.write(X).unwrap_err().is_conflict());
    assert_eq!(db.rows(X), before);
    let stored = db.header(X);
    assert_eq!(stored.owner(), *source.state.owner());
    assert_eq!((stored.pane_id, stored.outcome), (7, RunOutcome::Active));
    assert_eq!(destination.held(X).run.entries[1], entry(2, "destination"));
    assert_eq!(destination.runs.pending_ids().collect::<Vec<_>>(), [X]);
}

#[test]
fn release_checks_the_owner_as_well_as_the_revision() {
    let db = Db::new();
    db.save(&stored_run("x", 7));
    let (mut server, _) = Server::started(&db, vec![agent(7, "x"), shell(8)]);
    server.update(vec![shell(8)]);
    db.write(vec![Mutation::delete(rows::RUN_ENTITY, Pred::eq("uid", X))]);
    let recreated = owned_by(stored_run("x", 3), "h2", "main");
    db.write(vec![rows::run_mutation(&recreated, REV_ABSENT)]);
    let held = server.held(X);
    assert_eq!(db.revision(X), held.revision);
    let before = db.rows(X);
    assert!(server.write(X).unwrap_err().is_conflict());
    assert_eq!(db.rows(X), before);
    // The revision alone would have let this server close the other host's run.
    db.apply(vec![rows::run_mutation(&held.run, held.revision)])
        .unwrap();
}

#[test]
fn run_that_was_never_stored_is_created_even_when_released() {
    let db = Db::new();
    db.save(&stored_run("x", 7));
    let (mut server, _) = Server::started(&db, vec![agent(7, "x"), shell(8)]);
    // The next component adds new runs; give this one the shape of a run not yet written.
    let held = server.runs.held.get_mut(X).unwrap();
    held.revision = REV_ABSENT;
    held.stored_through = 0;
    db.write(vec![
        Mutation::delete(rows::RUN_ENTITY, Pred::eq("uid", X)),
        Mutation::delete(rows::ENTRY_ENTITY, Pred::eq("run_id", X)),
    ]);
    server.update(vec![shell(8)]);
    server.write(X).unwrap();
    assert_eq!(db.header(X).outcome, RunOutcome::Closed);
    assert_eq!(db.texts(X), [(1, "original".to_owned())]);
}
