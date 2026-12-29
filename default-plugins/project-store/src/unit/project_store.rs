use super::*;
use agent_proto::agents::{rows, AgentRun, RunEntry, RunEntryKind, RunOutcome};
use agent_proto::run_history;
use project_data::store::Local;
use std::collections::BTreeMap;
use yinz_plugin_sdk::testing::{self, Harness};
use yinz_plugin_sdk::types::{
    data::FsEntry,
    internal_ids::DataRowId,
    plugin_data::{AttrDef, Pred, SortDir, REV_ABSENT},
};
use yinz_plugin_sdk::{json, protocol, Actor, Json, Plugin};

struct Guest<F> {
    host_id: HostId,
    operation: Option<F>,
}

impl<F> Plugin for Guest<F>
where
    F: FnOnce(&ProjectStore<'_, '_>),
{
    fn load(&mut self, _: BTreeMap<String, String>, host: &mut Host<'_>) {
        let operation = self.operation.take().unwrap();
        operation(&ProjectStore::new(host, &self.host_id));
    }
}

/// Commands that a turn must send, in order. Data commands run against `db` while they are
/// scripted, so an edit made between two of them is a concurrent one.
pub(crate) struct Script(Vec<(PluginCommand, Result<TypedReply, String>)>);

impl Script {
    pub(crate) fn new() -> Self {
        Self(Vec::new())
    }

    pub(crate) fn fetch(&mut self, request: FetchRequest, rows: DataRows) {
        self.0
            .push((fetch(request), Ok(TypedReply::DataFetch(rows))));
    }

    pub(crate) fn read(&mut self, db: &impl Backend, request: FetchRequest) -> DataRows {
        let result = db.fetch(&request).unwrap();
        self.fetch(request, result.clone());
        result
    }

    pub(crate) fn count(&mut self, db: &impl Backend, request: FetchRequest) {
        let result = db.count(&request).unwrap();
        self.0
            .push((count(request), Ok(TypedReply::Unsigned(result))));
    }

    pub(crate) fn apply(&mut self, db: &impl Backend, mutations: Vec<Mutation>) {
        let reply = db
            .apply(mutations.clone())
            .map(TypedReply::DataApply)
            .map_err(|error| match error {
                WriteError::Conflict(message) => format!("data conflict: {message}"),
                WriteError::Failed(message) => message,
            });
        self.0.push((apply(mutations), reply));
    }

    pub(crate) fn send(&mut self, command: PluginCommand, reply: TypedReply) {
        self.0.push((command, Ok(reply)));
    }

    pub(crate) fn append(&mut self, later: Self) {
        self.0.extend(later.0);
    }

    /// The plugin looks for the legacy file before it reads the first chunk.
    pub(crate) fn cached(&mut self, files: &[&str]) {
        let entries = files
            .iter()
            .map(|file| FsEntry {
                path: format!("/cache/{file}"),
                metadata: None,
            })
            .collect();
        self.send(cache(), TypedReply::FsList(entries));
    }

    fn file(&mut self, offset: u64, bytes: Vec<u8>) {
        if offset == 0 {
            self.cached(&["other.json", "projects.json"]);
        }
        self.0.push((file(offset), Ok(TypedReply::FsRead(bytes))));
    }

    pub(crate) fn deny(&mut self, command: PluginCommand, reason: &str) {
        self.0.push((command, Err(reason.into())));
    }

    pub(crate) fn queue<P: Plugin>(self, harness: &mut Harness<P>) {
        for (command, reply) in self.0 {
            match reply {
                Ok(reply) => harness.expect(command, reply),
                Err(error) => harness.expect_refused(command, &error),
            }
            .unwrap();
        }
    }

    fn run<F, R>(self, host_id: &str, operation: F) -> R
    where
        F: FnOnce(&ProjectStore<'_, '_>) -> R,
    {
        use std::cell::RefCell;
        let result = RefCell::new(None);
        let run = |store: &ProjectStore<'_, '_>| {
            result.replace(Some(operation(store)));
        };
        let mut harness = Harness::start(
            Guest {
                operation: Some(run),
                host_id: host_id.into(),
            },
            testing::parent(),
        )
        .unwrap();
        self.queue(&mut harness);
        let actor = Actor {
            id: 9,
            generation: Some("aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee".into()),
        };
        harness.load(actor.clone(), BTreeMap::new(), false).unwrap();
        harness.verify().unwrap();
        for command in harness.commands() {
            assert_eq!(
                command.call.actor.as_ref().and_then(Option::as_ref),
                Some(&actor)
            );
        }
        result.into_inner().unwrap()
    }
}

pub(crate) fn cache() -> PluginCommand {
    PluginCommand::FsList {
        path: "/cache".into(),
    }
}

pub(crate) fn fetch(request: FetchRequest) -> PluginCommand {
    PluginCommand::DataFetch {
        request: request.in_namespace("shared:yinz"),
    }
}

fn count(request: FetchRequest) -> PluginCommand {
    PluginCommand::DataCount {
        request: request.in_namespace("shared:yinz"),
    }
}

pub(crate) fn apply(mutations: Vec<Mutation>) -> PluginCommand {
    PluginCommand::DataApply {
        namespace: Some("shared:yinz".into()),
        mutations,
    }
}

pub(crate) fn declaration(def: EntityDef) -> PluginCommand {
    PluginCommand::DataDefineEntity {
        namespace: Some("shared:yinz".into()),
        def,
        allow_destructive: false,
    }
}

fn file(offset: u64) -> PluginCommand {
    PluginCommand::FsRead {
        path: "/cache/projects.json".into(),
        max_bytes: Some(4_194_304),
        offset: Some(offset),
    }
}

pub(crate) fn database() -> Local {
    let db = Local::shared("project-store");
    db.define_all(&store::shared_defs()).unwrap();
    db
}

pub(crate) fn registry() -> FetchRequest {
    FetchRequest::entity("project").limit(1000).select([
        "id",
        "rev",
        "name",
        "root",
        "worktree_dir",
        "remote",
        "worktree_status",
        "common_dir",
        "discovered",
        "replaced_ids",
        "provider_identity",
    ])
}

pub(crate) fn put(name: &str, root: &str) -> Mutation {
    projects::to_mutation(&projects::validate(name, root).unwrap())
}

#[test]
fn declarations_are_nondestructive_and_stop_on_refusal() {
    let db = Local::shared("project-store");
    let defs = store::shared_defs();
    let mut script = Script::new();
    for def in &defs {
        script.0.push((
            declaration(def.clone()),
            Ok(TypedReply::DataSchema(db.define(def).unwrap())),
        ));
    }
    script.run("local", |store| store.define()).unwrap();

    let mut script = Script::new();
    script.deny(declaration(defs[0].clone()), "denied");
    assert!(script
        .run("local", |store| store.define())
        .unwrap_err()
        .contains("project\x60: declaring entity: host: denied"));
}

#[test]
fn registry_read_failures_prevent_edits() {
    let mut script = Script::new();
    script.deny(fetch(registry()), "read denied");
    assert!(script
        .run("local", |s| s.remember("p", Some("/p"), None))
        .unwrap_err()
        .message()
        .contains("read denied"));

    let mut harness = Harness::start(
        Guest {
            operation: Some(|s: &ProjectStore<'_, '_>| {
                assert!(s.list().unwrap_err().contains("invalid success"));
            }),
            host_id: "local".into(),
        },
        testing::parent(),
    )
    .unwrap();
    harness.expect_raw(
        protocol::encode_command(fetch(registry())).unwrap(),
        Ok(Json::Null),
    );
    let actor = Actor {
        id: 7,
        generation: None,
    };
    harness.load(actor.clone(), BTreeMap::new(), false).unwrap();
    harness.verify().unwrap();
    assert_eq!(
        harness.commands()[0]
            .call
            .actor
            .as_ref()
            .and_then(Option::as_ref),
        Some(&actor)
    );

    for cursor in [None, Some(DataRowId::new(12))] {
        let mut script = Script::new();
        let page = DataRows {
            columns: registry().select,
            rows: vec![],
            truncated: true,
            next_cursor: cursor,
        };
        script.fetch(registry(), page.clone());
        if let Some(cursor) = cursor {
            script.fetch(registry().after_id(cursor), page);
        }
        let error = script.run("local", |s| s.forget("p")).unwrap_err();
        assert!(error.message().contains("cannot finish pagination"));
    }

    let mut script = Script::new();
    let cursor = DataRowId::new(12);
    script.fetch(
        registry(),
        DataRows {
            columns: registry().select,
            rows: vec![],
            truncated: true,
            next_cursor: Some(cursor),
        },
    );
    script.fetch(
        registry().after_id(cursor),
        DataRows {
            columns: vec!["name".into()],
            rows: vec![],
            truncated: false,
            next_cursor: None,
        },
    );
    assert!(script
        .run("local", |s| s.remember("p", Some("/p"), None))
        .unwrap_err()
        .message()
        .contains("requested projection"));
}

#[test]
fn registry_pages_keep_layout_and_original_row_identity_across_schema_addition() {
    let db = database();
    let joined = db.joined(store::SHARED, "another-plugin");
    db.apply(
        (0..1000)
            .map(|n| put(&format!("first-{n}"), "/first"))
            .chain([put("second", "/second")])
            .collect(),
    )
    .unwrap();
    let mut script = Script::new();
    let mut whole = script.read(&db, registry());
    assert!(whole.truncated);
    let mut def = store::project_def();
    def.attrs
        .insert(1, AttrDef::text("other").default("/wrong"));
    joined.define(&def).unwrap();
    let page = script.read(&db, registry().after_id(whole.next_cursor.unwrap()));
    assert_eq!(page.len(), 1);
    let before = page.rows[0].clone();
    whole.rows.extend(page.rows);
    whole.truncated = false;
    let (_, mutations) = projects::plan_remember(&whole, "second", None, Some("/trees")).unwrap();
    script.apply(&db, mutations);
    let project = script
        .run("local", |s| s.remember("second", None, Some("/trees")))
        .unwrap()
        .project;
    assert_eq!(project.root, "/second");
    let after = joined
        .fetch(&registry().filter(Pred::eq("name", "second")))
        .unwrap();
    assert_eq!(after.rows[0][0], before[0]);
    assert_eq!(after.rows[0][1], DataValue::Int(2));
    assert_eq!(
        after.get(&after.rows[0], "root"),
        Some(&DataValue::from("/second"))
    );
    assert_eq!(
        after.get(&after.rows[0], "worktree_dir"),
        Some(&DataValue::from("/trees"))
    );
}

#[test]
fn registry_edits_commit_original_guards_as_one_batch() {
    let db = database();
    let joined = db.joined(store::SHARED, "another-plugin");
    let mut discovered = projects::validate("found", "/work").unwrap();
    discovered.discovered = true;
    db.apply(vec![projects::to_mutation(&discovered)]).unwrap();

    let mut script = Script::new();
    let original = script.read(&db, registry());
    let (_, writes) = projects::plan_remember(&original, "work", Some("/work"), None).unwrap();
    assert!(
        matches!(&writes[1], Mutation::AssertRows { filter, .. } if *filter == Pred::is_in("root", ["/work"]))
    );
    script.apply(&db, writes);
    let work = script
        .run("local", |s| s.remember("work", Some("/work"), None))
        .unwrap();
    assert_eq!(work.replaced.as_deref(), Some("found"));
    assert_eq!(work.project.replaced_ids.len(), 1);
    assert_eq!(
        projects::from_rows(&joined.fetch(&registry()).unwrap()).len(),
        1
    );

    let mut script = Script::new();
    let before = script.read(&db, registry());
    script.apply(
        &db,
        projects::plan_rename(&before, "work", "new")
            .unwrap()
            .mutations,
    );
    assert_eq!(
        script.run("local", |s| s.rename("work", "new")).unwrap().0,
        "work"
    );

    let mut new = projects::validate("new", "/work").unwrap();
    new.remote = Some("https://example.test/org/repo.git".into());
    let mut target = projects::validate("target", "/target").unwrap();
    target.remote = new.remote.clone();
    db.apply(vec![
        projects::to_mutation(&new),
        projects::to_mutation(&target),
    ])
    .unwrap();

    let mut script = Script::new();
    let before = script.read(&db, registry());
    script.apply(
        &db,
        projects::plan_merge(&before, "new", "target")
            .unwrap()
            .mutations,
    );
    let (replaced, project) = script.run("local", |s| s.merge("new", "target")).unwrap();
    assert_eq!(
        (replaced.as_str(), project.name.as_str()),
        ("new", "target")
    );

    let mut script = Script::new();
    let before = script.read(&db, registry());
    script.apply(
        &db,
        vec![
            projects::assert_projects(&before, "name", &["target"]).unwrap(),
            projects::delete_mutation("target"),
        ],
    );
    assert_eq!(
        script.run("local", |s| s.forget("target")).unwrap(),
        project
    );
    assert!(joined.fetch(&registry()).unwrap().is_empty());
}

#[test]
fn changed_or_replaced_rows_and_new_destinations_conflict() {
    for (name, replace) in [("source", false), ("source", true), ("target", false)] {
        let db = database();
        let joined = db.joined(store::SHARED, "another-plugin");
        db.apply(vec![put("source", "/original")]).unwrap();
        let mut script = Script::new();
        let before = script.read(&db, registry());
        let writes = projects::plan_rename(&before, "source", "target")
            .unwrap()
            .mutations;
        if replace {
            joined.apply(vec![projects::delete_mutation(name)]).unwrap();
        }
        joined.apply(vec![put(name, "/concurrent")]).unwrap();
        let concurrent = joined.fetch(&registry()).unwrap();
        assert_ne!(before, concurrent);
        script.apply(&db, writes);
        let error = script
            .run("local", |s| s.rename("source", "target"))
            .unwrap_err();
        assert!(error.is_conflict(), "{error}");
        assert_eq!(joined.fetch(&registry()).unwrap(), concurrent);
    }
}

#[test]
fn only_an_apply_host_conflict_is_typed_as_a_conflict() {
    let db = database();
    let mut script = Script::new();
    let before = script.read(&db, registry());
    let (_, writes) = projects::plan_remember(&before, "p", Some("/p"), None).unwrap();
    script.deny(apply(writes), "permission denied: data conflict: embedded");
    assert!(!script
        .run("local", |s| s.remember("p", Some("/p"), None))
        .unwrap_err()
        .is_conflict());
}

pub(crate) fn archived(id: &str, host: &str, session: &str, started_at_ms: i64) -> AgentRun {
    AgentRun {
        id: id.into(),
        pane_id: 1,
        yinz_session_name: session.into(),
        host_id: host.into(),
        session_id: id.into(),
        origin_run_id: None,
        previous_run_id: None,
        start_cwd: None,
        kind: "codex".into(),
        cwd: Some("/work/tree".into()),
        host: None,
        settings: Default::default(),
        bubblewrap: None,
        started_at_ms,
        ended_at_ms: Some(started_at_ms + 1),
        outcome: RunOutcome::Active,
        revision: 10,
        summarized_revision: 0,
        summary: None,
        entries: vec![],
    }
}

pub(crate) fn prompt(revision: u64, text: &str) -> RunEntry {
    RunEntry {
        revision,
        event_id: None,
        worker_id: None,
        conversation_turn_id: None,
        tool: None,
        kind: RunEntryKind::Prompt,
        text: text.into(),
        created_at_ms: Some(revision as i64),
    }
}

pub(crate) fn payload_only(db: &impl Backend, run: &AgentRun) {
    db.apply(vec![Mutation::put(rows::RUN_ENTITY)
        .uid(&run.id)
        .set("pane_id", run.pane_id)
        .set("session_id", run.session_id.as_str())
        .set("host_id", &run.host_id)
        .set("yinz_session_name", &run.yinz_session_name)
        .set("kind", run.kind.as_str())
        .set("active", false)
        .set("started_at_ms", run.started_at_ms)
        .set("payload", json!(run).to_string())
        .build()])
        .unwrap();
}

pub(crate) fn timeline(id: &str) -> FetchRequest {
    FetchRequest::entity("agent_run_entry").filter(Pred::eq("run_id", id))
}

pub(crate) fn detail(
    script: &mut Script,
    db: &impl Backend,
    id: &str,
    from: Option<i64>,
    limit: u32,
    first: Option<i64>,
    last: Option<i64>,
) {
    script.read(db, rows::run_by_id_request(id));
    script.count(db, timeline(id));
    let page = timeline(id).limit(limit);
    script.read(
        db,
        match from {
            Some(from) => page
                .filter(Pred::gte("revision", from))
                .sort_by("revision", SortDir::Asc),
            None => page.sort_by("revision", SortDir::Desc),
        },
    );
    if let (Some(_), Some(last)) = (from, last) {
        script.count(db, timeline(id).filter(Pred::gt("revision", last)));
    }
    if let Some(before) = first.or(from) {
        script.count(db, timeline(id).filter(Pred::lt("revision", before)));
    }
}

#[test]
fn archive_listing_tracks_scanned_rows_and_scopes_runs() {
    let db = database();
    for (id, host, session, time) in [
        ("other-host", "remote", "main", 4),
        ("other-session", "local", "side", 3),
        ("legacy", "", "main", 2),
        ("owned", "local", "main", 1),
    ] {
        db.apply(rows::run_mutations(
            &archived(id, host, session, time),
            REV_ABSENT,
        ))
        .unwrap();
    }
    db.apply(vec![
        put("work", "/work"),
        Mutation::update(rows::RUN_ENTITY, Pred::eq("uid", "other-host"))
            .set("header", "null")
            .build(),
    ])
    .unwrap();

    let mut script = Script::new();
    script.read(
        &db,
        run_history::list_runs_request(&Filter::default(), 1, 0),
    );
    script.read(
        &db,
        run_history::list_runs_request(&Filter::default(), 1, 2),
    );
    script.run("local", |s| {
        let first = s.runs(Filter::default(), None, 0, Some(1)).unwrap();
        assert_eq!(first.runs[0].id, "other-session");
        assert_eq!(first.next_offset, Some(2));
        let next = s
            .runs(Filter::default(), None, first.next_offset.unwrap(), Some(1))
            .unwrap();
        assert_eq!(next.runs[0].id, "legacy");
    });

    for (session, project, ids) in [
        (None, None, vec!["other-session", "owned"]),
        (Some("main"), None, vec!["legacy", "owned"]),
        (None, Some("work"), vec!["other-session", "legacy", "owned"]),
    ] {
        let filter = Filter {
            host_id: project.is_none().then(|| "local".into()),
            yinz_session_name: session.map(Into::into),
            ..Filter::default()
        };
        let mut expected = filter.clone();
        let mut script = Script::new();
        if project.is_some() {
            script.read(&db, registry());
            expected.root = Some(run_history::RootScope::new("/work", "local".into()));
            // A valid remote header must also be excluded by the named project's host scope.
            db.apply(rows::run_mutations(
                &archived("remote-valid", "remote", "main", 5),
                REV_ABSENT,
            ))
            .unwrap();
        }
        script.read(&db, run_history::list_runs_request(&expected, 20, 0));
        let page = script
            .run("local", |s| s.runs(filter, project, 0, None))
            .unwrap();
        assert_eq!(
            page.runs
                .iter()
                .map(|run| run.id.as_str())
                .collect::<Vec<_>>(),
            ids
        );
    }

    let mut script = Script::new();
    let request = run_history::list_runs_request(&Filter::default(), 1, u32::MAX as usize);
    let mut fake = db
        .fetch(&run_history::list_runs_request(&Filter::default(), 1, 0))
        .unwrap();
    fake.truncated = true;
    script.fetch(request, fake);
    assert!(script
        .run("local", |s| s.runs(
            Filter::default(),
            None,
            u32::MAX,
            Some(1)
        ))
        .unwrap_err()
        .contains("offset cannot advance"));
}

#[test]
fn archive_rejects_a_named_project_with_an_explicit_root() {
    Script::new().run("local", |s| {
        let filter = Filter {
            root: Some(run_history::RootScope::new("/restricted", "local".into())),
            ..Filter::default()
        };
        let expected = "choose either a named project or an explicit root filter";
        assert_eq!(
            s.runs(filter.clone(), Some("work"), 0, None).unwrap_err(),
            expected
        );
        assert_eq!(
            s.search(filter, Some("work"), Some("work"), "needle", true, None)
                .unwrap_err(),
            expected
        );
    });
}

#[test]
fn archive_timeline_advances_past_unknown_entries_and_preserves_exact_text() {
    let db = database();
    let mut run = archived("split", "local", "main", 0);
    let full = "x".repeat(run_history::ENTRY_TEXT_CHARS + 1);
    run.entries = vec![prompt(2, &full), prompt(3, "last")];
    db.apply(rows::run_mutations(&run, REV_ABSENT)).unwrap();
    db.apply(vec![Mutation::put(rows::ENTRY_ENTITY)
        .uid("split#1")
        .set("run_id", "split")
        .set("revision", 1_i64)
        .set("kind", "future-kind")
        .set("text", "unreadable")
        .build()])
        .unwrap();

    let mut script = Script::new();
    detail(&mut script, &db, "split", Some(1), 1, None, None);
    script.count(&db, timeline("split").filter(Pred::gt("revision", 1_i64)));
    detail(&mut script, &db, "split", Some(2), 1, Some(2), Some(2));
    detail(&mut script, &db, "split", Some(3), 1, Some(3), Some(3));
    detail(&mut script, &db, "split", None, 2, Some(2), None);
    detail(&mut script, &db, "split", Some(i64::MAX), 1, None, None);
    detail(&mut script, &db, "split", Some(i64::MAX), 1, None, None);
    script.run("local", |s| {
        let first = s.run("split", Timeline::From(1), Some(1)).unwrap().page;
        assert!(first.entries.is_empty());
        assert_eq!(first.total, 3);
        assert!(!first.earlier);
        assert_eq!(first.next_revision, Some(2));
        let exact = s
            .run(
                "split",
                Timeline::From(first.next_revision.unwrap()),
                Some(1),
            )
            .unwrap()
            .page;
        assert_eq!(exact.entries[0].text, full);
        assert!(exact.truncated_revisions.is_empty());
        assert!(exact.earlier);
        assert_eq!(exact.next_revision, Some(3));
        let last = s.run("split", Timeline::From(3), Some(1)).unwrap().page;
        assert_eq!(last.entries[0].text, "last");
        assert_eq!(last.next_revision, None);
        let newest = s.run("split", Timeline::Newest, Some(2)).unwrap().page;
        assert_eq!(
            newest
                .entries
                .iter()
                .map(|e| e.revision)
                .collect::<Vec<_>>(),
            [2, 3]
        );
        assert_eq!(newest.truncated_revisions, [2]);
        assert!(newest.earlier);
        assert_eq!(newest.next_revision, None);
        for timeline in [
            Timeline::From(i64::MAX as u64),
            Timeline::Around(i64::MAX as u64),
        ] {
            let end = s.run("split", timeline, Some(1)).unwrap().page;
            assert!(end.entries.is_empty());
            assert!(end.earlier);
            assert_eq!(end.next_revision, None);
        }
    });
}

#[test]
fn archive_around_revision_keeps_the_anchor_on_short_pages() {
    let db = database();
    let mut run = archived("short", "local", "main", 0);
    run.entries = (1..=6).map(|n| prompt(n, "event")).collect();
    db.apply(rows::run_mutations(&run, REV_ABSENT)).unwrap();
    for (limit, first) in [(1, 5), (2, 4), (3, 3)] {
        let mut script = Script::new();
        detail(
            &mut script,
            &db,
            "short",
            Some(first),
            limit,
            Some(first),
            Some(5),
        );
        let page = script
            .run("local", |s| {
                s.run("short", Timeline::Around(5), Some(limit))
            })
            .unwrap()
            .page;
        assert_eq!(page.entries.len(), limit as usize);
        assert_eq!(page.entries.last().unwrap().revision, 5);
        assert_eq!(page.next_revision, Some(6));
        assert!(page.earlier);
    }
}

#[test]
fn search_detail_keeps_a_match_cut_from_its_context_by_the_byte_limit() {
    let db = database();
    let mut run = archived("large", "local", "main", 0);
    run.entries = vec![
        prompt(
            1,
            &"x".repeat(yinz_plugin_sdk::types::plugin_data::MAX_FETCH_BYTES),
        ),
        prompt(2, "needle"),
        prompt(3, "more"),
    ];
    db.apply(rows::run_mutations(&run, REV_ABSENT)).unwrap();
    let mut script = Script::new();
    detail(&mut script, &db, "large", Some(1), 3, Some(1), Some(1));
    detail(&mut script, &db, "large", Some(2), 3, Some(2), Some(3));
    let page = script
        .run("local", |s| s.run("large", Timeline::Around(2), Some(3)))
        .unwrap()
        .page;
    assert_eq!(page.entries, run.entries[1..]);
    assert!(page.earlier);
    assert_eq!(page.next_revision, None);
}

#[test]
fn archive_around_revision_skips_context_that_fills_the_preview_budget() {
    let db = database();
    let mut run = archived("heavy", "local", "main", 0);
    // JSON expands each control character to a six-byte escape.
    let heavy = "\u{1}".repeat(run_history::ENTRY_TEXT_CHARS);
    run.entries = (1..=3).map(|n| prompt(n, &heavy)).collect();
    db.apply(rows::run_mutations(&run, REV_ABSENT)).unwrap();
    let mut script = Script::new();
    detail(&mut script, &db, "heavy", Some(1), 3, Some(1), Some(2));
    detail(&mut script, &db, "heavy", Some(3), 3, Some(3), Some(3));
    let page = script
        .run("local", |s| s.run("heavy", Timeline::Around(3), Some(3)))
        .unwrap()
        .page;
    assert_eq!(page.entries, [prompt(3, &heavy)]);
    assert!(page.earlier);
    assert_eq!(page.next_revision, None);
}

#[test]
fn archive_newest_discarded_window_reports_earlier_history() {
    let db = database();
    let mut run = archived("split", "local", "main", 0);
    run.entries = vec![prompt(1, "first")];
    db.apply(rows::run_mutations(&run, REV_ABSENT)).unwrap();
    db.apply(vec![Mutation::put(rows::ENTRY_ENTITY)
        .uid("split#2")
        .set("run_id", "split")
        .set("revision", 2_i64)
        .set("kind", "future-kind")
        .set("text", "unreadable")
        .build()])
        .unwrap();

    let mut script = Script::new();
    detail(&mut script, &db, "split", None, 1, Some(2), None);
    detail(&mut script, &db, "split", Some(0), 1, Some(1), Some(1));
    script.run("local", |s| {
        let newest = s.run("split", Timeline::Newest, Some(1)).unwrap().page;
        assert_eq!(newest.total, 2);
        assert!(newest.entries.is_empty());
        assert!(newest.earlier);
        assert_eq!(newest.next_revision, None);
        let from_start = s.run("split", Timeline::From(0), Some(1)).unwrap().page;
        assert_eq!(from_start.entries, [prompt(1, "first")]);
        assert_eq!(from_start.next_revision, Some(2));
    });

    db.apply(vec![Mutation::delete(
        rows::ENTRY_ENTITY,
        Pred::eq("run_id", "split").and(Pred::eq("revision", 1_i64)),
    )])
    .unwrap();
    let mut script = Script::new();
    detail(&mut script, &db, "split", None, 1, Some(2), None);
    let newest = script
        .run("local", |s| s.run("split", Timeline::Newest, Some(1)))
        .unwrap()
        .page;
    assert_eq!(newest.total, 1);
    assert!(newest.entries.is_empty());
    assert!(!newest.earlier);
    assert_eq!(newest.next_revision, None);
}

#[test]
fn archive_rejects_out_of_range_raw_revisions_before_callbacks() {
    Script::new().run("local", |s| {
        for rev in [i64::MAX as u64 + 1, u64::MAX] {
            for mode in [Timeline::From(rev), Timeline::Around(rev)] {
                assert!(s
                    .run("split", mode, None)
                    .unwrap_err()
                    .contains("out of range"));
            }
        }
    });
}

#[test]
fn archive_pages_inline_legacy_history_and_respects_read_denials() {
    let db = database();
    let mut run = archived("inline", "", "historic", 0);
    run.entries = vec![prompt(2, "first"), prompt(7, "last")];
    payload_only(&db, &run);
    let mut script = Script::new();
    detail(&mut script, &db, "inline", Some(2), 1, None, None);
    detail(&mut script, &db, "inline", Some(3), 1, None, None);
    detail(&mut script, &db, "inline", None, 1, None, None);
    script.run("local", |s| {
        let first = s.run("inline", Timeline::Around(2), Some(1)).unwrap();
        assert_eq!(first.run.yinz_session_name.as_str(), "historic");
        assert_eq!(first.page.entries, [prompt(2, "first")]);
        assert_eq!(first.page.total, 2);
        assert_eq!(first.page.next_revision, Some(3));
        assert!(!first.page.earlier);
        let second = s.run("inline", Timeline::From(3), Some(1)).unwrap().page;
        let newest = s.run("inline", Timeline::Newest, Some(1)).unwrap().page;
        assert_eq!(second, newest);
        assert_eq!(second.entries, [prompt(7, "last")]);
        assert!(second.earlier);
        assert_eq!(second.next_revision, None);
    });

    let mut script = Script::new();
    script.read(&db, rows::run_by_id_request("inline"));
    script.deny(count(timeline("inline")), "count denied");
    assert!(script
        .run("local", |s| s.run("inline", Timeline::Newest, None))
        .unwrap_err()
        .contains("count denied"));
    let mut script = Script::new();
    script.read(&db, rows::run_by_id_request("inline"));
    script.count(&db, timeline("inline"));
    script.deny(
        fetch(
            timeline("inline")
                .limit(20)
                .sort_by("revision", SortDir::Desc),
        ),
        "entries denied",
    );
    assert!(script
        .run("local", |s| s.run("inline", Timeline::Newest, None))
        .unwrap_err()
        .contains("entries denied"));
}

#[test]
fn predecessors_keep_the_reachable_prefix_and_report_damage() {
    for failure in ["missing", "denied", "repeated"] {
        let db = database();
        let mut anchor = archived("anchor", "local", "main", 3);
        let mut near = archived("near", "", "older", 2);
        anchor.previous_run_id = Some("near".into());
        near.previous_run_id = Some(
            if failure == "repeated" {
                "anchor"
            } else {
                "older"
            }
            .into(),
        );
        payload_only(&db, &anchor);
        payload_only(&db, &near);
        let mut script = Script::new();
        script.read(&db, rows::run_by_id_request("anchor"));
        script.read(&db, rows::run_by_id_request("near"));
        match failure {
            "missing" => {
                script.read(&db, rows::run_by_id_request("older"));
            },
            "denied" => script.deny(fetch(rows::run_by_id_request("older")), "denied"),
            _ => {},
        }
        let chain = script.run("local", |s| s.predecessors("anchor")).unwrap();
        assert_eq!(chain.anchor.id, "anchor");
        assert_eq!(chain.runs[0].id, "near");
        assert_eq!(chain.runs.len(), 1);
        assert!(chain.diagnostic.unwrap().contains(failure));
    }

    let mut script = Script::new();
    script.deny(fetch(rows::run_by_id_request("anchor")), "anchor denied");
    assert!(script
        .run("local", |s| s.predecessors("anchor"))
        .unwrap_err()
        .contains("anchor denied"));
    let db = database();
    let mut script = Script::new();
    script.read(&db, rows::run_by_id_request("anchor"));
    assert!(script
        .run("local", |s| s.predecessors("anchor"))
        .unwrap_err()
        .contains("no such run"));
}

#[test]
fn explicit_run_search_honors_scope_and_reports_truncation() {
    let db = database();
    let mut run = archived("work", "remote", "main", 0);
    run.entries = vec![prompt(1, "needle one"), prompt(2, "needle two")];
    db.apply(rows::run_mutations(&run, REV_ABSENT)).unwrap();
    db.apply(vec![put("work", "/work")]).unwrap();
    let mut script = Script::new();
    let specific = rows::run_by_id_request("work");
    let wrong_host = Filter {
        host_id: Some("local".into()),
        ..Filter::default()
    };
    script.read(&db, specific.clone().filter(wrong_host.pred().unwrap()));
    script.read(&db, registry());
    script.read(&db, specific.clone());
    script.read(&db, specific);
    script.read(
        &db,
        FetchRequest::entity("agent_run_entry")
            .select(["id", "run_id", "revision", "kind", "created_at_ms", "text"])
            .sort_by("id", SortDir::Desc)
            .limit(100)
            .filter(Pred::is_in("run_id", ["work"])),
    );
    script.read(
        &db,
        FetchRequest::entity("agent_run")
            .filter(Pred::is_in("uid", ["work"]))
            .select(["payload", "host_id", "yinz_session_name"])
            .limit(1),
    );
    script.run("local", |s| {
        assert!(s
            .search(wrong_host, None, Some("work"), "needle", true, Some(1))
            .unwrap()
            .hits
            .is_empty());
        assert!(s
            .search(
                Filter::default(),
                Some("work"),
                Some("work"),
                "needle",
                true,
                Some(1)
            )
            .unwrap()
            .hits
            .is_empty());
        let found = s
            .search(
                Filter::default(),
                None,
                Some("work"),
                "needle",
                true,
                Some(1),
            )
            .unwrap();
        assert!(found.truncated);
        assert_eq!(found.hits.len(), 1);
        assert_eq!(found.hits[0].revision, 2);
        assert_eq!(found.runs["work"].host_id.as_str(), "remote");
    });
}

const LEGACY_JSON: &[u8] = br#"{"work":{"name":"work","root":"/imported"}}"#;

pub(crate) fn markers(host: &str) -> FetchRequest {
    store::import_marker_request(&HostId::new(host), "projects")
}

pub(crate) fn import_writes(
    host: &str,
    projects: impl IntoIterator<Item = Mutation>,
) -> Vec<Mutation> {
    let guard = Mutation::AssertRows {
        entity: "import_marker".into(),
        filter: Pred::eq("host_id", host)
            .or(Pred::eq("host_id", ""))
            .and(Pred::eq("what", "projects")),
        rows: vec![],
    };
    [guard]
        .into_iter()
        .chain(projects)
        .chain([store::import_marker_mutation(
            &HostId::new(host),
            "projects",
        )])
        .collect()
}

#[test]
fn chunked_import_retries_reads_and_tracks_claims_by_host() {
    let db = database();
    let joined = db.joined(store::SHARED, "another-plugin");
    // Keep the persisted root short while crossing the boundary in an ignored string.
    let mut bytes = br#"{"work":{"name":"work","root":"/imported","extra":""#.to_vec();
    bytes.resize(4_194_303, b'a');
    bytes.extend_from_slice("é\"}}".as_bytes());
    let offset = 4_194_304;

    let mut script = Script::new();
    script.deny(fetch(markers("first")), "marker denied");
    let error = script.run("first", |s| s.import_legacy()).unwrap_err();
    assert!(!error.is_conflict());
    assert!(error.message().contains("marker denied"));
    assert!(joined.fetch(&registry()).unwrap().is_empty());
    assert!(joined.fetch(&markers("first")).unwrap().is_empty());

    let mut script = Script::new();
    script.read(&db, markers("first"));
    script.file(0, bytes[..offset].to_vec());
    script.deny(file(offset as u64), "second chunk denied");
    assert!(script
        .run("first", |s| s.import_legacy())
        .unwrap_err()
        .message()
        .contains("second chunk denied"));
    assert!(joined.fetch(&registry()).unwrap().is_empty());
    assert!(joined.fetch(&markers("first")).unwrap().is_empty());

    let mut script = Script::new();
    script.read(&db, markers("first"));
    script.file(0, bytes[..offset].to_vec());
    script.file(offset as u64, bytes[offset..].to_vec());
    script.apply(&db, import_writes("first", [put("work", "/imported")]));
    script.read(&db, markers("first"));
    script.run("first", |s| {
        assert_eq!(s.import_legacy().unwrap(), Import::Imported { projects: 1 });
        assert_eq!(s.import_legacy().unwrap(), Import::Skipped);
    });
    let first = joined.fetch(&registry()).unwrap();
    assert_eq!(projects::from_rows(&first)["work"].root, "/imported");
    assert_eq!(first.rows[0][1], DataValue::Int(1));

    let mut script = Script::new();
    script.read(&db, markers("second"));
    script.file(0, br#"{"work":{"name":"work","root":"/other"}}"#.to_vec());
    script.apply(&db, import_writes("second", [put("work", "/other")]));
    assert_eq!(
        script.run("second", |s| s.import_legacy()).unwrap(),
        Import::Imported { projects: 1 }
    );
    let second = joined.fetch(&registry()).unwrap();
    assert_eq!(second.rows[0][0], first.rows[0][0]);
    assert_eq!(second.rows[0][1], DataValue::Int(2));
    assert_eq!(projects::from_rows(&second)["work"].root, "/other");
    assert_eq!(
        joined
            .count(&FetchRequest::entity("import_marker"))
            .unwrap(),
        2
    );
}

#[test]
fn legacy_markers_persist_across_host_claims() {
    let db = database();
    let joined = db.joined(store::SHARED, "another-plugin");
    db.apply(vec![Mutation::put("import_marker")
        .uid("projects")
        .set("what", "projects")
        .build()])
        .unwrap();
    let legacy = joined.fetch(&markers("")).unwrap();
    for host in ["first", "second"] {
        let mut script = Script::new();
        script.read(&db, markers(host));
        script.apply(
            &db,
            vec![store::import_marker_mutation(
                &HostId::new(host),
                "projects",
            )],
        );
        assert_eq!(
            script.run(host, |s| s.import_legacy()).unwrap(),
            Import::Skipped
        );
    }
    assert!(joined.fetch(&registry()).unwrap().is_empty());
    assert_eq!(joined.fetch(&markers("")).unwrap(), legacy);
    assert_eq!(
        joined
            .count(&FetchRequest::entity("import_marker"))
            .unwrap(),
        3
    );
}

#[test]
fn malformed_legacy_bytes_record_only_the_marker() {
    let mut invalid = br#"{"work":{"name":"work","root":"/imported","extra":""#.to_vec();
    invalid.extend_from_slice(b"\xff\"}}");
    for bytes in [invalid, b"{broken json".to_vec()] {
        let db = database();
        let joined = db.joined(store::SHARED, "another-plugin");
        db.apply(vec![put("work", "/original")]).unwrap();
        let original = joined.fetch(&registry()).unwrap();
        let mut script = Script::new();
        script.read(&db, markers("host"));
        script.file(0, bytes);
        script.apply(&db, import_writes("host", []));
        assert_eq!(
            script.run("host", |s| s.import_legacy()).unwrap(),
            Import::Imported { projects: 0 }
        );
        assert_eq!(joined.fetch(&registry()).unwrap(), original);
        assert_eq!(joined.count(&markers("host")).unwrap(), 1);
    }
}

#[test]
fn a_late_matching_marker_prevents_project_writes() {
    for host in ["host", ""] {
        let db = database();
        let joined = db.joined(store::SHARED, "another-plugin");
        db.apply(vec![put("work", "/edited")]).unwrap();
        let edited = joined.fetch(&registry()).unwrap();
        let mut script = Script::new();
        script.read(&db, markers("host"));
        script.file(0, LEGACY_JSON.to_vec());
        joined
            .apply(vec![store::import_marker_mutation(
                &HostId::new(host),
                "projects",
            )])
            .unwrap();
        script.apply(&db, import_writes("host", [put("work", "/imported")]));
        assert!(script
            .run("host", |s| s.import_legacy())
            .unwrap_err()
            .is_conflict());
        assert_eq!(joined.fetch(&registry()).unwrap(), edited);
        assert_eq!(
            joined
                .count(&FetchRequest::entity("import_marker"))
                .unwrap(),
            1
        );
    }
}

#[test]
fn late_apply_failure_rolls_back_import_before_retry() {
    let db = Local::shared("project-store");
    db.define(&store::project_def()).unwrap();
    db.define(
        &EntityDef::new("import_marker", 2)
            .attr(AttrDef::text("what").required().unique())
            .attr(AttrDef::text("host_id").indexed().required().default("")),
    )
    .unwrap();
    let joined = db.joined(store::SHARED, "another-plugin");
    db.apply(vec![
        put("work", "/original"),
        store::import_marker_mutation(&HostId::new("other"), "projects"),
    ])
    .unwrap();
    let before = joined.fetch(&registry()).unwrap();
    let existing_markers = joined
        .fetch(&FetchRequest::entity("import_marker"))
        .unwrap();
    let mut script = Script::new();
    script.read(&db, markers("local"));
    script.file(0, LEGACY_JSON.to_vec());
    script.apply(&db, import_writes("local", [put("work", "/imported")]));
    let error = script.run("local", |s| s.import_legacy()).unwrap_err();
    assert!(
        error.message().to_ascii_lowercase().contains("unique"),
        "{error}"
    );
    assert_eq!(joined.fetch(&registry()).unwrap(), before);
    assert_eq!(
        joined
            .fetch(&FetchRequest::entity("import_marker"))
            .unwrap(),
        existing_markers
    );

    joined
        .apply(vec![Mutation::delete(
            "import_marker",
            Pred::eq("host_id", "other"),
        )])
        .unwrap();
    let mut script = Script::new();
    script.read(&db, markers("local"));
    script.file(0, LEGACY_JSON.to_vec());
    script.apply(&db, import_writes("local", [put("work", "/imported")]));
    assert_eq!(
        script.run("local", |s| s.import_legacy()).unwrap(),
        Import::Imported { projects: 1 }
    );
    let after = joined.fetch(&registry()).unwrap();
    assert_eq!(after.rows[0][0], before.rows[0][0]);
    assert_eq!(after.rows[0][1], DataValue::Int(2));
    assert_eq!(projects::from_rows(&after)["work"].root, "/imported");
    assert_eq!(joined.count(&markers("local")).unwrap(), 1);
}

#[test]
fn a_missing_legacy_file_imports_nothing_and_records_the_marker() {
    let db = database();
    let mut script = Script::new();
    script.read(&db, markers("host"));
    script.cached(&["other.json"]);
    script.apply(&db, import_writes("host", []));
    script.read(&db, markers("host"));
    script.run("host", |s| {
        assert_eq!(s.import_legacy().unwrap(), Import::Imported { projects: 0 });
        assert_eq!(s.import_legacy().unwrap(), Import::Skipped);
    });
    assert!(db.fetch(&registry()).unwrap().is_empty());
}

#[test]
fn an_unreadable_cache_records_no_marker() {
    let db = database();
    let mut script = Script::new();
    script.read(&db, markers("host"));
    script.deny(cache(), "cache denied");
    let error = script.run("host", |s| s.import_legacy()).unwrap_err();
    assert!(error.message().contains("cache denied"), "{error}");
    assert!(db.fetch(&markers("host")).unwrap().is_empty());
}

fn checkout(root: &str) -> Repository {
    Repository {
        common_dir: Some(format!("{root}/.git")),
        ..Repository::folder(root)
    }
}

#[test]
fn discovery_writes_once_and_reports_why_a_write_was_lost() {
    let db = database();
    let found = [checkout("/work")];
    let discovery = |db: &Local, script: &mut Script| {
        let rows = script.read(db, registry());
        projects::plan_discovery(&rows, &found).unwrap().1
    };

    let mut script = Script::new();
    let writes = discovery(&db, &mut script);
    script.deny(apply(writes), "disk full");
    let lost = script.run("local", |s| s.discover(&found)).unwrap();
    assert_eq!(lost.unsaved.as_deref(), Some("disk full"));
    assert_eq!(lost.registry["work"].root, "/work");
    assert!(db.fetch(&registry()).unwrap().is_empty());

    let mut script = Script::new();
    let writes = discovery(&db, &mut script);
    db.apply(vec![put("mine", "/work")]).unwrap();
    let edited = db.fetch(&registry()).unwrap();
    script.apply(&db, writes);
    let error = script.run("local", |s| s.discover(&found)).unwrap_err();
    assert!(error.is_conflict(), "{error}");
    assert_eq!(db.fetch(&registry()).unwrap(), edited);

    let mut script = Script::new();
    let writes = discovery(&db, &mut script);
    script.apply(&db, writes);
    assert!(discovery(&db, &mut script).is_empty());
    script.run("local", |s| {
        for _ in 0..2 {
            let saved = s.discover(&found).unwrap();
            assert_eq!(saved.unsaved, None);
            assert_eq!(saved.registry.keys().collect::<Vec<_>>(), ["mine"]);
        }
    });
    let stored = projects::from_rows(&db.fetch(&registry()).unwrap());
    assert_eq!(stored["mine"].common_dir.as_deref(), Some("/work/.git"));
}

#[test]
fn errors_keep_the_hosts_words_and_name_the_command_that_helps() {
    let mut script = Script::new();
    for _ in 0..2 {
        script.deny(fetch(registry()), "read denied");
    }
    script.read(&database(), registry());
    script.read(&database(), registry());
    script.run("local", |s| {
        assert_eq!(s.list().unwrap_err(), "read denied");
        assert_eq!(s.discover(&[]).unwrap_err().message(), "read denied");
        assert_eq!(
            s.forget("absent").unwrap_err().message(),
            "unknown project absent; call project_list"
        );
        assert_eq!(
            s.runs(Filter::default(), Some("absent"), 0, None)
                .unwrap_err(),
            "unknown project absent; use project-list"
        );
    });
}
