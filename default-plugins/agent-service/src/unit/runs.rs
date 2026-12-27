use super::*;
use crate::state::tests::{pane, report, tab};
use agent_proto::wire::AgentEvent;
use project_data::store::Local;
use serde_json::json;
use std::cell::{Cell, RefCell};

pub(super) type Reply = std::result::Result<DataRows, String>;
pub(super) type Hook = Box<dyn FnMut(&Db, &FetchRequest, Reply) -> Reply>;
pub(super) type Written = std::result::Result<ApplyReport, WriteError>;
type WriteHook = Box<dyn FnMut(&Db, Vec<Mutation>) -> Written>;
pub(super) type Commands = Vec<(u32, Option<String>)>;

impl Runs {
    /// The stored header and the revision it was read at. A run loaded with entries above its
    /// header holds a later run revision than this one until its next write.
    pub(super) fn baseline(&self, run_id: &str) -> Option<(&AgentRun, DataRevision)> {
        let held = self.held.get(run_id)?;
        Some((&held.base, held.revision))
    }
}

/// The real store, with small pages, a hook that can change a reply or commit during a read, and one
/// that carries out this server's writes.
pub(super) struct Db {
    pub(super) local: Local,
    pub(super) page: Cell<u32>,
    hook: RefCell<Option<Hook>>,
    write_hook: RefCell<Option<WriteHook>>,
    reads: Cell<usize>,
}

impl Db {
    pub(super) fn new() -> Self {
        let local = Local::shared("agent-service");
        local.define_all(&store::shared_defs()).unwrap();
        Self {
            local,
            page: Cell::new(u32::MAX),
            hook: RefCell::default(),
            write_hook: RefCell::default(),
            reads: Cell::new(0),
        }
    }

    pub(super) fn on_read(&self, hook: impl FnMut(&Db, &FetchRequest, Reply) -> Reply + 'static) {
        *self.hook.borrow_mut() = Some(Box::new(hook));
    }

    pub(super) fn on_write(&self, hook: impl FnMut(&Db, Vec<Mutation>) -> Written + 'static) {
        *self.write_hook.borrow_mut() = Some(Box::new(hook));
    }

    /// Fail every read of this run, or only those of its entries.
    pub(super) fn unreadable(&self, run: &'static str) {
        self.on_read(move |_, request, reply| {
            if request.filter == rows::run_by_id_request(run).filter {
                return Err("injected".to_owned());
            }
            reply
        });
    }

    pub(super) fn heal(&self) {
        *self.hook.borrow_mut() = None;
        *self.write_hook.borrow_mut() = None;
    }

    /// Before this server's next writes, commit these runs as another server would, one for each.
    pub(super) fn race(&self, runs: Vec<AgentRun>) {
        let mut runs = runs.into_iter();
        self.on_write(move |db, mutations| {
            if let Some(run) = runs.next() {
                db.save(&run);
            }
            db.local.apply(mutations)
        });
    }

    /// Write as another server would, through its own connection.
    pub(super) fn write(&self, mutations: Vec<Mutation>) {
        self.local
            .joined(store::SHARED, "other-server")
            .apply(mutations)
            .unwrap();
    }

    /// Every stored column of a run and its entries.
    pub(super) fn rows(&self, id: &str) -> (DataRows, DataRows) {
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

    pub(super) fn revision(&self, id: &str) -> DataRevision {
        let current = self
            .local
            .fetch(&rows::run_revisions_request([id.to_owned()]))
            .unwrap();
        match current.rows.first().map(|row| current.get(row, "rev")) {
            Some(Some(DataValue::Int(revision))) => DataRevision::new(*revision),
            _ => REV_ABSENT,
        }
    }

    pub(super) fn save(&self, run: &AgentRun) {
        self.write(rows::run_mutations(run, self.revision(&run.id)));
    }

    pub(super) fn header(&self, id: &str) -> AgentRun {
        read_header(id, &self.local).unwrap().unwrap().0
    }

    pub(super) fn texts(&self, id: &str) -> Vec<(u64, String)> {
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

    fn apply(&self, mutations: Vec<Mutation>) -> Written {
        let Some(mut hook) = self.write_hook.borrow_mut().take() else {
            return self.local.apply(mutations);
        };
        let written = hook(self, mutations);
        *self.write_hook.borrow_mut() = Some(hook);
        written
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
pub(super) struct Server<'a> {
    pub(super) db: &'a Db,
    pub(super) name: &'static str,
    pub(super) state: State,
    pub(super) runs: Runs,
}

impl<'a> Server<'a> {
    pub(super) fn new(db: &'a Db, host: &str, name: &'static str) -> Self {
        Self {
            db,
            name,
            state: State::new(crate::state::tests::rows_of(host, name), Vec::new()),
            runs: Runs::default(),
        }
    }

    /// A server that restores its runs with this first view.
    pub(super) fn started(db: &'a Db, panes: Vec<PaneInfo>) -> (Self, Commands) {
        let mut server = Self::new(db, "h1", "main");
        let effects = server.observe(panes);
        server.runs.restore(&server.state, db).unwrap();
        let commands = server.settle(&effects).unwrap();
        (server, commands)
    }

    pub(super) fn observe(&mut self, panes: Vec<PaneInfo>) -> Effects {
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

    pub(super) fn settle(&mut self, effects: &Effects) -> std::result::Result<Commands, String> {
        let (commands, result) = self.runs.settle(&self.state, effects, 99, self.db);
        result
            .map(|()| published(commands))
            .map_err(|err| err.to_string())
    }

    pub(super) fn update(&mut self, panes: Vec<PaneInfo>) -> Commands {
        let effects = self.observe(panes);
        self.settle(&effects).unwrap()
    }

    /// Record a hook of a Claude agent. An error is returned beside the commands it did not stop.
    pub(super) fn event(
        &mut self,
        pane: u32,
        fields: serde_json::Value,
    ) -> (Commands, std::result::Result<(), String>) {
        self.event_at(pane, fields, 50)
    }

    pub(super) fn event_at(
        &mut self,
        pane: u32,
        fields: serde_json::Value,
        now_ms: i64,
    ) -> (Commands, std::result::Result<(), String>) {
        let hook = crate::capture::tests::hook(fields);
        let json = serde_json::to_string(&hook).unwrap();
        let event = AgentEvent::from_hook("claude", TerminalId::new(pane), &hook, json);
        let (commands, result) = self.runs.record(&self.state, &event, now_ms, self.db);
        (published(commands), result.map_err(|err| err.to_string()))
    }

    /// Record a hook that must not fail.
    pub(super) fn hook(&mut self, pane: u32, fields: serde_json::Value) -> Commands {
        let (commands, result) = self.event(pane, fields);
        result.unwrap();
        commands
    }

    pub(super) fn persist(&mut self) -> std::result::Result<(), String> {
        self.runs.persist(self.db).map_err(|err| err.to_string())
    }

    /// Hold back a tab report, so that the state is staged until [`Server::unstage`].
    pub(super) fn stage(&mut self, panes: Vec<PaneInfo>) {
        self.state.stage_panes(report([(0, panes)]));
        assert!(self.state.is_settling());
    }

    pub(super) fn unstage(&mut self) -> Commands {
        let effects = self.state.settle_tabs(&[tab(0, TabId::new(10), true)]);
        self.settle(&effects).unwrap()
    }

    /// Which pane holds each run.
    pub(super) fn bound(&self) -> Vec<(u32, &str)> {
        self.runs
            .bindings
            .iter()
            .map(|(pane, binding)| (*pane, binding.run.as_str()))
            .collect()
    }

    pub(super) fn held(&self, id: &str) -> &Held {
        &self.runs.held[id]
    }

    pub(super) fn outcome(&self, id: &str) -> (RunOutcome, Option<Pending>) {
        let held = self.held(id);
        assert_eq!(
            held.run.ended_at_ms.is_some(),
            held.run.outcome != RunOutcome::Active
        );
        (held.run.outcome, held.pending)
    }

    /// Record an entry the way event assembly will.
    pub(super) fn append(&mut self, id: &str, text: &str) -> u64 {
        let held = self.runs.held.get_mut(id).unwrap();
        held.run.revision += 1;
        held.run.entries.push(entry(held.run.revision, text));
        held.mark(Pending::Edit);
        held.run.revision
    }

    pub(super) fn write(&self, id: &str) -> std::result::Result<ApplyReport, WriteError> {
        self.db.apply(self.runs.pending_writes(id).unwrap())
    }
}

/// The run id each command gives to a pane.
pub(super) fn published(commands: Vec<PluginCommand>) -> Commands {
    commands
        .into_iter()
        .map(|command| match command {
            PluginCommand::SetPaneAgentRun {
                pane_id: PaneId::Terminal(pane),
                run_id,
            } => (pane.get(), run_id),
            other => panic!("unexpected command: {other:?}"),
        })
        .collect()
}

pub(super) fn entry(revision: u64, text: &str) -> RunEntry {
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

pub(super) fn tool(revision: u64) -> RunEntry {
    RunEntry {
        kind: RunEntryKind::ToolResult,
        event_id: Some(format!("tool-{revision}")),
        ..entry(revision, &format!("output {revision}"))
    }
}

pub(super) fn texts(run: &AgentRun) -> Vec<(u64, String)> {
    run.entries
        .iter()
        .map(|entry| (entry.revision, entry.text.clone()))
        .collect()
}

/// An active run of `session` in `pane` on server `h1`/`main`, with one entry.
pub(super) fn stored_run(session: &str, pane: u32) -> AgentRun {
    serde_json::from_value(json!({
        "id": format!("claude:{session}"), "pane_id": pane, "kind": "claude",
        "session_id": session, "host_id": "h1", "yinz_session_name": "main",
        "started_at_ms": 1, "revision": 1, "entries": [entry(1, "original")],
    }))
    .unwrap()
}

pub(super) fn owned_by(mut run: AgentRun, host: &str, session: &str) -> AgentRun {
    run.host_id = HostId::new(host);
    run.yinz_session_name = SessionName::new(session);
    run
}

pub(super) fn shell(id: u32) -> PaneInfo {
    pane(TerminalId::new(id), "shell", Some("zsh"))
}

/// A pane whose provider record reports this conversation.
pub(super) fn agent(id: u32, session: &str) -> PaneInfo {
    record(id, json!({"session_id": session}))
}

pub(super) fn record(id: u32, fields: serde_json::Value) -> PaneInfo {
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

pub(super) fn hidden(mut pane: PaneInfo) -> PaneInfo {
    pane.focus.is_suppressed = true;
    pane
}

pub(super) fn set(pane: u32, run: &str) -> (u32, Option<String>) {
    (pane, Some(run.to_owned()))
}

/// The event `name` of a conversation, with these fields.
pub(super) fn event(name: &str, session: &str, mut fields: serde_json::Value) -> serde_json::Value {
    fields["hook_event_name"] = json!(name);
    fields["session_id"] = json!(session);
    fields
}

pub(super) fn start(session: &str, source: &str) -> serde_json::Value {
    event("SessionStart", session, json!({"source": source}))
}

pub(super) fn prompt(session: &str, text: &str) -> serde_json::Value {
    event(
        "UserPromptSubmit",
        session,
        json!({"prompt_id": "p", "prompt": text}),
    )
}

/// One part of the message `m`.
pub(super) fn part(session: &str, index: u64, is_last: bool) -> serde_json::Value {
    let delta = format!("part{index} ");
    let fields = json!({"prompt_id": "p", "message_id": "m", "index": index, "final": is_last,
        "delta": delta});
    event("MessageDisplay", session, fields)
}

/// The end of a conversation, with the worker messages recovered from its transcript.
pub(super) fn end(session: &str, recovered: &[&str]) -> serde_json::Value {
    if recovered.is_empty() {
        return event("SessionEnd", session, json!({}));
    }
    let messages: Vec<_> = recovered
        .iter()
        .map(|text| {
            json!({"source_id": format!("claude:{session}:w:{text}"), "turn_id": "work",
                "worker_id": "w", "created_at_ms": 5, "text": text, "incomplete": false})
        })
        .collect();
    event(
        "SessionEnd",
        session,
        json!({"assistant_messages": messages}),
    )
}

pub(super) fn words(run: &AgentRun) -> Vec<&str> {
    run.entries
        .iter()
        .map(|entry| entry.text.as_str())
        .collect()
}

pub(super) fn exited(id: u32, session: &str) -> PaneInfo {
    record(id, json!({"session_id": session, "state": "Exited"}))
}

pub(super) const X: &str = "claude:x";
pub(super) const Y: &str = "claude:y";
pub(super) const INCOMPLETE: &str = "\n[incomplete message: missing or truncated content]";
pub(super) const ADOPTED: (RunOutcome, Option<Pending>) =
    (RunOutcome::Active, Some(Pending::Adopt));
pub(super) const UNCHANGED: (RunOutcome, Option<Pending>) = (RunOutcome::Active, None);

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
        // Adoption reads the same run. It fails and is tried again later.
        let error = server.settle(&effects).unwrap_err();
        assert!(error.contains(X), "{fault}: {error}");
        assert_eq!(server.bound(), [(8, Y)], "{fault}");
        assert!(!server.runs.held.contains_key(X), "{fault}");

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

            // A pane that arrives later waits too.
            let all = || vec![agent(named, "x"), agent(other, "x"), agent(3, "x")];
            assert_eq!(server.update(all()), []);
            assert_eq!(server.bound(), [(named, X)]);
            assert_eq!(server.outcome(X), UNCHANGED);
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
                (vec![on(1), on(2)], vec![], 1),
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
fn agent_settings_survive_in_the_run_header() {
    let db = Db::new();
    db.save(&stored_run("x", 7));
    let mut pane = agent(7, "x");
    let settings = yinz_types::agent::AgentSettings::new(Some("opus"), Some("high"));
    pane.process.agent_settings = settings.clone();
    let (mut server, _) = Server::started(&db, vec![pane]);
    server.persist().unwrap();
    assert_eq!(db.header(X).header().settings, settings);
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
fn waiting_pane_takes_the_run_only_when_its_holder_goes() {
    // Pane 7 holds X, adopted or restored, and pane 8 is on it too.
    type Hide = fn(PaneInfo) -> PaneInfo;
    let shown: Hide = |pane| pane;
    let leave: [fn() -> Option<PaneInfo>; 4] = [
        || None,
        || Some(shell(7)),
        || Some(agent(7, "new")),
        || Some(record(7, json!({"session_id": "x", "state": "Exited"}))),
    ];
    for restored in [false, true] {
        for hide in [shown, hidden] {
            for leave in leave {
                let db = Db::new();
                let stored = stored_run("x", 7);
                db.save(&if restored {
                    stored
                } else {
                    owned_by(stored, "h2", "other")
                });
                let (mut server, commands) = Server::started(&db, vec![agent(7, "x")]);
                assert_eq!(commands, [set(7, X)]);
                let outcome = server.outcome(X);
                for (holder, waiting) in [(shown, hide), (shown, shown), (hidden, shown)] {
                    let panes = vec![holder(agent(7, "x")), waiting(agent(8, "x"))];
                    assert_eq!(server.update(panes), []);
                    assert_eq!(server.bound(), [(7, X)]);
                    assert_eq!(server.outcome(X), outcome);
                }

                let panes = || leave().into_iter().chain([hide(agent(8, "x"))]).collect();
                let mut commands = server.update(panes());
                assert_eq!(commands.pop(), Some(set(8, X)));
                let cleared = leave().map(|_| (7, None));
                assert_eq!(commands, Vec::from_iter(cleared));
                assert_eq!(server.bound(), [(8, X)]);
                assert_eq!(server.outcome(X), ADOPTED);
                assert_eq!(server.update(panes()), []);

                // Now the former holder waits, if its agent comes back to the run.
                if leave().is_some_and(|pane| pane == agent(7, "new")) {
                    let both = vec![agent(7, "x"), hide(agent(8, "x"))];
                    assert_eq!(server.update(both), []);
                    assert_eq!(server.update(vec![agent(7, "x")]), [set(7, X)]);
                    assert_eq!(server.outcome(X), ADOPTED);
                }
            }
        }
    }
}

#[test]
fn visible_panes_take_a_run_before_suppressed_ones() {
    let db = foreign_runs();
    let (mut server, commands) = Server::started(
        &db,
        vec![hidden(agent(1, "x")), agent(2, "x"), agent(3, "x")],
    );
    assert_eq!(commands, [set(2, X)]);
    let panes = || vec![hidden(agent(1, "x")), agent(3, "x")];
    assert_eq!(server.update(panes()), [set(3, X)]);
    assert_eq!(server.update(vec![hidden(agent(1, "x"))]), [set(1, X)]);
    assert_eq!(server.outcome(X), ADOPTED);
    assert_eq!(server.update(vec![shell(4)]), []);
    assert_eq!(
        server.outcome(X),
        (RunOutcome::Closed, Some(Pending::Adopt))
    );
}

#[test]
fn waiting_pane_whose_agent_ended_does_not_take_the_run() {
    for change in [PaneChange::CommandReleased, PaneChange::Replaced] {
        let db = Db::new();
        db.save(&stored_run("x", 7));
        let (mut server, _) = Server::started(&db, vec![agent(7, "x"), agent(8, "x")]);
        // The record of the agent that ended still names the conversation.
        let effects = Effects {
            panes: vec![(TerminalId::new(8), change)],
            ..Default::default()
        };
        assert_eq!(server.settle(&effects).unwrap(), []);
        assert_eq!(server.update(vec![agent(8, "x")]), []);
        assert_eq!(server.bound(), []);
        assert_eq!(
            server.outcome(X),
            (RunOutcome::Closed, Some(Pending::Release))
        );
        // A record that names another run shows a new agent, which can come back to this one.
        assert_eq!(server.update(vec![agent(8, "new")]), []);
        assert_eq!(server.update(vec![agent(8, "x")]), [set(8, X)]);
        assert_eq!(server.outcome(X), ADOPTED);
    }
}

/// A store in which X, Y and Z belong to another server.
fn foreign_runs() -> Db {
    let db = Db::new();
    for session in ["x", "y", "z"] {
        db.save(&owned_by(stored_run(session, 3), "h2", "other"));
    }
    db
}

/// A store in which X and Y are this server's, in panes 1 and 2.
fn restorable_runs() -> Db {
    let db = Db::new();
    db.save(&stored_run("x", 1));
    db.save(&stored_run("y", 2));
    db
}

#[test]
fn pane_that_changes_conversation_adopts_the_new_run_in_the_same_settle() {
    for new in [None, Some(5), Some(8)] {
        for hide in [|pane| pane, hidden] {
            let db = foreign_runs();
            let (mut server, _) = Server::started(&db, vec![agent(7, "x")]);
            let panes = || {
                let new = new.map(|id| agent(id, "x"));
                Vec::from_iter([hide(agent(7, "y"))].into_iter().chain(new))
            };
            let mut commands = server.update(panes());
            assert_eq!(commands.remove(0), (7, None));
            commands.sort();
            let mut expected = vec![set(7, Y)];
            expected.extend(new.map(|id| set(id, X)));
            expected.sort();
            assert_eq!(commands, expected);
            assert_eq!(server.outcome(Y), ADOPTED);
            assert_eq!(
                server.outcome(X),
                if new.is_some() {
                    ADOPTED
                } else {
                    (RunOutcome::Replaced, Some(Pending::Adopt))
                }
            );
            assert_eq!(server.update(panes()), []);
        }
    }
}

#[test]
fn panes_that_trade_runs_each_get_their_own_in_one_settle() {
    let z = "claude:z";
    let db = foreign_runs();
    let (mut server, _) = Server::started(&db, vec![agent(1, "x"), agent(2, "y")]);
    assert_eq!(server.bound(), [(1, X), (2, Y)]);
    let panes = || vec![agent(1, "y"), agent(2, "x")];
    assert_eq!(
        server.update(panes()),
        [(2, None), (1, None), set(1, Y), set(2, X)]
    );
    assert_eq!(server.update(panes()), []);
    let panes = || vec![agent(1, "x"), agent(2, "z"), agent(3, "y")];
    assert_eq!(
        server.update(panes()),
        [(2, None), (1, None), set(1, X), set(2, z), set(3, Y)]
    );
    assert_eq!(server.bound(), [(1, X), (2, z), (3, Y)]);
    for run in [X, Y, z] {
        assert_eq!(server.outcome(run), ADOPTED);
    }
    assert_eq!(server.update(panes()), []);
}

#[test]
fn pane_retries_a_failed_read_of_its_new_run() {
    let db = foreign_runs();
    let (mut server, _) = Server::started(&db, vec![agent(7, "x")]);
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

#[test]
fn clearing_a_run_id_spares_the_id_of_another_run() {
    let db = foreign_runs();
    let (mut server, _) = Server::started(&db, vec![agent(7, "x")]);
    let other = record(7, json!({"session_id": "new", "run_id": "claude:new"}));
    assert_eq!(server.update(vec![other, agent(8, "x")]), [set(8, X)]);
}

/// What can happen to pane 7 before its record shows the run id that was just published to it.
#[test]
fn run_id_published_just_before_its_binding_ends_is_cleared() {
    let cleared = || vec![(7, None)];
    for stale in [None, Some("claude:z")] {
        let on = |session: &str, run: Option<&str>| {
            record(7, json!({"session_id": session, "run_id": run}))
        };
        let exited = |session: &str, run: Option<&str>| {
            let fields = json!({"session_id": session, "run_id": run, "state": "Exited"});
            record(7, fields)
        };
        let opened = |db| {
            let (server, commands) = Server::started(db, vec![on("x", stale)]);
            assert_eq!(commands, [set(7, X)]);
            server
        };
        let db = foreign_runs();

        // The agent exits. A view that shows the id later needs no second clear.
        let mut server = opened(&db);
        assert_eq!(server.update(vec![exited("x", stale)]), cleared());
        for shown in [stale, Some(X), None] {
            assert_eq!(server.update(vec![exited("x", shown)]), []);
        }
        assert!(server.runs.unseen.is_empty());

        // The pane is rerun or its command ends.
        for change in [PaneChange::Replaced, PaneChange::CommandReleased] {
            let mut server = opened(&db);
            let effects = Effects {
                panes: vec![(TerminalId::new(7), change)],
                ..Default::default()
            };
            assert_eq!(server.settle(&effects).unwrap(), cleared());
        }

        // The agent moves to another run and exits, while the record shows any earlier id.
        for shown in [stale, Some(X), None] {
            let mut server = opened(&db);
            let moved = vec![on("y", stale)];
            assert_eq!(server.update(moved), [(7, None), set(7, Y)]);
            assert_eq!(server.update(vec![exited("y", shown)]), cleared());
            assert_eq!(server.update(vec![exited("y", Some(Y))]), []);
        }

        // The record is replaced by one without an id, which can still receive this one.
        let mut server = opened(&db);
        assert_eq!(server.update(vec![shell(7)]), []);
        assert_eq!(server.update(vec![exited("new", None)]), cleared());

        // The pane vanishes, and its record with it. Nothing is left to clear in a new pane.
        let mut server = opened(&db);
        assert_eq!(server.update(vec![shell(8)]), []);
        assert_eq!(
            server.outcome(X),
            (RunOutcome::Closed, Some(Pending::Adopt))
        );
        assert!(server.runs.unseen.is_empty());
        assert_eq!(server.update(vec![exited("x", stale)]), []);

        // Once the id was shown, or another writer replaced it, a different id is not ours.
        for shown in [Some(X), Some("claude:new")] {
            let mut server = opened(&db);
            assert_eq!(server.update(vec![on("x", shown)]), []);
            assert_eq!(server.update(vec![exited("new", Some("claude:new"))]), []);
            assert_eq!(server.bound(), []);
        }
    }
}

/// Where one pane is: which run its agent is on, and whether the pane is suppressed.
type Place = (Option<&'static str>, bool);
type Layout = [Place; 3];
/// The run id in each pane's record.
type Ids = BTreeMap<u32, String>;

/// A run id that another service put in the records. No pane's agent is on it.
const OTHER: &str = "claude:z";

/// Settle one view and check the rule for who holds a run. Returns the commands.
fn settle_by_the_rule(runs: &mut Runs, db: &Db, layout: &Layout, state: &State) -> Commands {
    let is_on = |pane: u32, run: &str| layout[pane as usize - 1].0 == Some(run);
    let before = runs.bindings.clone();
    let commands = settle_view(runs, db, state);
    for (pane, run) in &commands {
        if let Some(run) = run {
            assert!(is_on(*pane, run), "{run} published to {pane}");
        }
    }
    for run in [X, Y] {
        let holder = |bindings: &BTreeMap<u32, Binding>| {
            let mut holders = bindings.iter().filter(|(_, binding)| binding.run == run);
            let holder = holders.next().map(|(pane, _)| *pane);
            assert_eq!(holders.next(), None, "{run} has two holders");
            holder
        };
        let (old, new) = (holder(&before), holder(&runs.bindings));
        let first = (1..=3)
            .filter(|pane| is_on(*pane, run))
            .min_by_key(|pane| (layout[*pane as usize - 1].1, *pane));
        match (old, first) {
            (Some(old), _) if is_on(old, run) => assert_eq!(new, Some(old), "{run} was taken"),
            (_, Some(first)) => assert_eq!(new, Some(first), "{run} has the wrong holder"),
            // Without a live pane on it, a run can only stay where it was.
            (old, None) => assert!(new.is_none() || new == old, "{run} moved to another agent"),
        }
        if first.is_some() {
            assert_eq!(runs.held[run].run.outcome, RunOutcome::Active, "{run}");
        }
    }
    assert_settled(runs, db, state);
    commands
}

fn settle_view(runs: &mut Runs, db: &Db, state: &State) -> Commands {
    let (commands, result) = runs.settle(state, &Effects::default(), 99, db);
    result.unwrap();
    published(commands)
}

/// The same view again changes nothing.
fn assert_settled(runs: &mut Runs, db: &Db, state: &State) {
    let before = (runs.bindings.clone(), runs.held.clone());
    assert_eq!(settle_view(runs, db, state), [], "the same view again");
    assert!(before == (runs.bindings.clone(), runs.held.clone()));
}

/// Put these run ids and this agent state in the records of a view.
fn show(state: &mut State, ids: &Ids, agent_state: AgentState) {
    let panes = state.view.panes.iter_mut().flatten();
    for pane in panes.chain(&mut state.view.suppressed_panes) {
        if let Some(agent) = &mut pane.provider_agent {
            agent.run_id = ids.get(&pane.pane_id).cloned();
            agent.state = agent_state;
        }
    }
}

/// Carry out commands as the host does: a pane without an agent has no record to change.
fn apply(ids: &mut Ids, commands: &Commands, layout: &Layout) {
    for (pane, run) in commands {
        match run {
            Some(run) if layout[*pane as usize - 1].0.is_some() => {
                ids.insert(*pane, run.clone());
            },
            _ => {
                ids.remove(pane);
            },
        }
    }
}

/// Show every record as it is now. Only the pane that holds a run may have its id.
fn catch_up(runs: &mut Runs, db: &Db, state: &mut State, ids: &Ids, agent_state: AgentState) {
    show(state, ids, agent_state);
    assert_settled(runs, db, state);
    for (pane, id) in ids {
        let run = runs.bindings.get(pane).map(|bound| &bound.run);
        assert!(id == OTHER || run == Some(id), "{pane} kept {id}");
    }
}

/// Every placement of three panes on two runs, shown or suppressed, followed by every other one,
/// and then by the exit of every agent. With `lag`, each view is older than the last commands.
fn every_change_of_view_follows_the_rule(db: &Db, lag: bool) {
    let places: [Place; 5] = [
        (None, false),
        (Some("x"), false),
        (Some("x"), true),
        (Some("y"), false),
        (Some("y"), true),
    ];
    // Each late record costs more reads, and with fewer places this still covers both layers.
    let places = if lag { &places[..4] } else { &places[..] };
    let views = || -> Vec<(Layout, State)> {
        (0..places.len().pow(3))
            .map(|case| {
                let layout =
                    [0, 1, 2].map(|pane| places[case / places.len().pow(pane) % places.len()]);
                let panes = (1..).zip(layout).map(|(id, (session, suppressed))| {
                    let pane = session.map_or_else(|| shell(id), |session| agent(id, session));
                    if suppressed {
                        hidden(pane)
                    } else {
                        pane
                    }
                });
                let mut server = Server::new(db, "h1", "main");
                server.observe(panes.collect());
                let run = |session| if session == "x" { X } else { Y };
                (
                    layout.map(|(session, suppressed)| (session.map(run), suppressed)),
                    server.state,
                )
            })
            .collect()
    };
    let mut seconds = views();
    for (layout, state) in &mut views() {
        let mut first = Runs::default();
        let mut first_ids = Ids::new();
        if lag {
            let agents = (1..).zip(*layout).filter(|(_, place)| place.0.is_some());
            first_ids.extend(agents.map(|(pane, _)| (pane, OTHER.to_owned())));
        }
        show(state, &first_ids, AgentState::Busy);
        first.restore(state, db).unwrap();
        let first_commands = settle_by_the_rule(&mut first, db, layout, state);

        for (layout, state) in &mut seconds {
            let (mut runs, mut ids) = (first.clone(), first_ids.clone());
            if !lag {
                apply(&mut ids, &first_commands, layout);
            }
            // A record goes with its agent, and otherwise keeps its id in a new session.
            ids.retain(|pane, _| layout[*pane as usize - 1].0.is_some());
            show(state, &ids, AgentState::Busy);
            let commands = settle_by_the_rule(&mut runs, db, layout, state);
            if lag {
                apply(&mut ids, &first_commands, layout);
                let (mut runs, mut ids) = (runs.clone(), ids.clone());
                show(state, &ids, AgentState::Exited);
                let last_commands = settle_view(&mut runs, db, state);
                apply(&mut ids, &commands, layout);
                apply(&mut ids, &last_commands, layout);
                catch_up(&mut runs, db, state, &ids, AgentState::Exited);
                assert!(ids.values().all(|id| id == OTHER), "{ids:?}");

                show(state, &ids, AgentState::Busy);
            }
            apply(&mut ids, &commands, layout);
            catch_up(&mut runs, db, state, &ids, AgentState::Busy);
            for (pane, bound) in &runs.bindings {
                if layout[*pane as usize - 1].0 == Some(&bound.run) {
                    assert_eq!(ids.get(pane), Some(&bound.run));
                }
            }
        }
    }
}

#[test]
fn every_change_of_view_with_adopted_runs_follows_the_rule() {
    every_change_of_view_follows_the_rule(&foreign_runs(), false);
}

#[test]
fn every_change_of_view_with_adopted_runs_and_late_records_follows_the_rule() {
    every_change_of_view_follows_the_rule(&foreign_runs(), true);
}

#[test]
fn every_change_of_view_with_restored_runs_follows_the_rule() {
    every_change_of_view_follows_the_rule(&restorable_runs(), false);
}

#[test]
fn every_change_of_view_with_restored_runs_and_late_records_follows_the_rule() {
    every_change_of_view_follows_the_rule(&restorable_runs(), true);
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
    assert!(server.runs.held.is_empty() && server.runs.last_runs.is_empty());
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

#[test]
fn hydration_keeps_event_ids_beyond_a_page_of_large_tool_entries() {
    let db = Db::new();
    let mut run = stored_run("x", 7);
    run.revision = 128;
    run.entries = (1..=run.revision)
        .map(|revision| {
            let mut item = tool(revision);
            item.text = "x".repeat(16 * 1024);
            item
        })
        .collect();
    let first = run.entries[0].event_id.clone().unwrap();
    db.save(&run);
    db.page.set(9);
    let (server, _) = Server::started(&db, vec![agent(7, "x")]);
    assert_eq!(server.runs.recorded_revision(X, &first), Some(1));
    assert_eq!(server.held(X).run.entries.len(), 1);
}
