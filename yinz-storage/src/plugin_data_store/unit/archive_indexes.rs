use super::*;
use crate::data_access::PluginDataBackend;
use crate::plugin_data_store::{
    ddl::{archive_index_warm_up, WarmUp},
    query::{build_count_sql, build_fetch_sql},
    schema::EntitySchema,
    sqlite::{dialect::SQLITE, SqliteExec},
    value::SqlValue,
    SqlitePluginDataBackend,
};
use rusqlite::Connection;
use yinz_types::agent::history::{Cursor, Range};

const ARCHIVE: &str = "shared:yinz";

/// The archive's indexed columns, with the single-column indexes that compete for its reads.
fn archive_def(version: u32) -> EntityDef {
    EntityDef::new("agent_run_entry", version)
        .attr(AttrDef::text("run_id").indexed())
        .attr(AttrDef::int("revision"))
        .attr(AttrDef::int("created_at_ms").indexed())
        .attr(AttrDef::text("kind").indexed())
        .attr(AttrDef::text("text"))
        .attr(AttrDef::boolean("attribution_resolved").indexed())
        .attr(AttrDef::text("worker_id").indexed())
}

fn connect(dir: &tempfile::TempDir) -> Connection {
    Connection::open(dir.path().join("plugin-data.db")).unwrap()
}

fn schema(conn: &Connection, def: &EntityDef) -> EntitySchema {
    let row_id = conn
        .query_row(
            "SELECT id FROM store_entities WHERE namespace=?1 AND entity=?2",
            [ARCHIVE, &def.name],
            |row| row.get(0),
        )
        .unwrap();
    EntitySchema {
        row_id,
        def: def.clone(),
        owner_plugin: OWNER.into(),
    }
}

/// The suffixes of the archive indexes that exist.
fn archive_indexes(conn: &Connection) -> Vec<String> {
    conn.prepare(
        "SELECT substr(name, instr(name, '_archive_') + 9) FROM sqlite_master \
         WHERE type='index' AND instr(name, '_archive_') ORDER BY 1",
    )
    .unwrap()
    .query_map([], |row| row.get(0))
    .unwrap()
    .collect::<Result<_, _>>()
    .unwrap()
}

/// What a version 7 server runs when it declares the archive and the stored definition differs.
fn declare_version_7(conn: &Connection, schema: &EntitySchema) {
    let table = schema.table();
    for (suffix, order) in [
        ("revision", "revision DESC"),
        ("chronology", "created_at_ms DESC, revision DESC"),
    ] {
        conn.execute_batch(&format!(
            "CREATE INDEX IF NOT EXISTS \"{table}_archive_{suffix}\" ON \"{table}\" \
             (run_id, {order}, id ASC)"
        ))
        .unwrap();
    }
    let def = serde_json::to_string(&archive_def(7)).unwrap();
    conn.execute(
        "UPDATE store_entities SET version = 7, definition = ?1 WHERE id = ?2",
        rusqlite::params![def, schema.row_id],
    )
    .unwrap();
}

/// Where each archive index starts in the file, which a rebuild would move, and its definition.
fn archive_index_pages(conn: &Connection) -> Vec<(i64, String)> {
    conn.prepare(
        "SELECT rootpage, sql FROM sqlite_master \
         WHERE type='index' AND instr(name, '_archive_') ORDER BY name",
    )
    .unwrap()
    .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
    .unwrap()
    .collect::<Result<_, _>>()
    .unwrap()
}

fn plan(conn: &Connection, (sql, params): (String, Vec<DataValue>)) -> String {
    conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
        .unwrap()
        .query_map(
            rusqlite::params_from_iter(params.iter().map(SqlValue)),
            |row| row.get::<_, String>(3),
        )
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap()
        .join("\n")
}

fn fetch_plan(conn: &Connection, schema: &EntitySchema, request: &FetchRequest) -> String {
    let query = build_fetch_sql(&SQLITE, schema, request, None).unwrap();
    plan(conn, (query.sql, query.params))
}

fn count_plan(conn: &Connection, schema: &EntitySchema, request: &FetchRequest) -> String {
    plan(
        conn,
        build_count_sql(&SQLITE, schema, request, None).unwrap(),
    )
}

/// What `agent_proto::conversation` asks about the tool rows of a range with and without each end:
/// counts of the attributed and the unmarked ones, and the attributed ones in order.
fn activity_requests() -> (Vec<FetchRequest>, Vec<FetchRequest>) {
    let cursor = |at, revision| {
        Some(Cursor {
            created_at_ms: Some(at),
            revision,
        })
    };
    let mut counts = Vec::new();
    let mut ordered = Vec::new();
    for (start, end) in [
        (None, None),
        (None, cursor(50, 7)),
        (cursor(20, 3), None),
        (cursor(20, 3), cursor(50, 7)),
    ] {
        for worker in [None, Some("w")] {
            let range = Range {
                start,
                end,
                worker: worker.map(str::to_owned),
            };
            let mut tools = range
                .request("r")
                .filter(Pred::is_in("kind", ["tool_call", "tool_result"]))
                .select(["run_id", "revision", "kind", "created_at_ms"]);
            if let Some(at) = start.and_then(|c| c.created_at_ms) {
                tools = tools.filter(Pred::gte("created_at_ms", at));
                if let Some(at) = end.and_then(|c| c.created_at_ms) {
                    tools = tools.filter(Pred::lte("created_at_ms", at));
                }
            }
            let resolved = tools
                .clone()
                .filter(Pred::eq("attribution_resolved", true).and(match worker {
                    Some(worker) => Pred::eq("worker_id", worker),
                    None => Pred::is_null("worker_id"),
                }));
            counts.push(resolved.clone().filter(Pred::eq("kind", "tool_call")));
            counts.push(tools.filter(Pred::is_null("attribution_resolved")));
            for order in [SortDir::Asc, SortDir::Desc] {
                ordered.push(
                    resolved
                        .clone()
                        .sort_by("created_at_ms", order)
                        .sort_by("revision", order),
                );
            }
        }
    }
    (counts, ordered)
}

/// The store keeps no statistics, so a query that the run's index cannot answer alone can be
/// planned over every row of one kind or attribution, in every run.
fn assert_activity_reads_only_the_runs_index(conn: &Connection, schema: &EntitySchema) {
    let (counts, ordered) = activity_requests();
    let counts = counts
        .iter()
        .map(|r| (r, count_plan(conn, schema, r)))
        .collect::<Vec<_>>();
    let ordered = ordered.iter().map(|r| (r, fetch_plan(conn, schema, r)));
    for (request, detail) in counts.into_iter().chain(ordered) {
        assert!(
            detail.contains("COVERING INDEX") && detail.contains("archive_chronology (run_id=?"),
            "{detail}\n{request:?}"
        );
    }
}

#[test]
fn archive_order_indexes_support_fresh_and_upgraded_history_queries() {
    for upgrade_from in [None, Some(6), Some(7)] {
        let (store, dir) = store();
        let def = archive_def(8);
        if let Some(version) = upgrade_from {
            let old = archive_def(version);
            store.define_entity(ARCHIVE, OWNER, &old, false).unwrap();
            store
                .apply(
                    ARCHIVE,
                    &[Mutation::put(&def.name)
                        .set("run_id", "r")
                        .set("revision", 1_i64)
                        .build()],
                )
                .unwrap();
            if version == 7 {
                let conn = connect(&dir);
                declare_version_7(&conn, &schema(&conn, &old));
            }
        }
        store.define_entity(ARCHIVE, OWNER, &def, false).unwrap();
        let conn = connect(&dir);
        let schema = schema(&conn, &def);
        assert_eq!(archive_indexes(&conn), ["chronology", "revision"]);

        let base = FetchRequest::entity(&def.name).filter(Pred::eq("run_id", "r"));
        let latest = base
            .clone()
            .sort_by("revision", SortDir::Desc)
            .select(["revision", "run_id", "kind"])
            .limit(1);
        let page = base
            .filter(Pred::Not(Box::new(Pred::is_in(
                "kind",
                ["tool_call", "tool_result"],
            ))))
            .sort_by("created_at_ms", SortDir::Desc)
            .sort_by("revision", SortDir::Desc)
            .limit(100);
        let cursor = Cursor {
            created_at_ms: Some(50),
            revision: 7,
        };
        for (request, index) in [
            (latest, "archive_revision"),
            (page.clone(), "archive_chronology"),
            (page.filter(cursor.before()), "archive_chronology"),
        ] {
            let detail = fetch_plan(&conn, &schema, &request);
            assert!(
                detail.contains(index) && !detail.contains("TEMP B-TREE"),
                "{detail}"
            );
        }
        assert_activity_reads_only_the_runs_index(&conn, &schema);
        assert_eq!(
            store
                .count(ARCHIVE, &FetchRequest::entity(&def.name))
                .unwrap(),
            u64::from(upgrade_from.is_some())
        );
    }
}

/// Between plans of equal cost, the planner's choice depends on the order of the indexes.
#[test]
fn activity_plans_do_not_depend_on_the_order_of_the_other_indexes() {
    let (store, dir) = store();
    let mut def = archive_def(8);
    def.attrs.reverse();
    store.define_entity(ARCHIVE, OWNER, &def, false).unwrap();
    let conn = connect(&dir);
    assert_activity_reads_only_the_runs_index(&conn, &schema(&conn, &def));
}

#[test]
fn servers_of_both_versions_share_the_archive_indexes_without_rebuilding_them() {
    let (store, dir) = store();
    let def = archive_def(8);
    store.define_entity(ARCHIVE, OWNER, &def, false).unwrap();
    let conn = connect(&dir);
    let schema = schema(&conn, &def);
    let built = archive_index_pages(&conn);
    declare_version_7(&conn, &schema);
    assert_eq!(archive_index_pages(&conn), built);
    assert!(warm_up(&conn, ARCHIVE, &def).is_none());
    store.define_entity(ARCHIVE, OWNER, &def, false).unwrap();
    assert_eq!(archive_index_pages(&conn), built);
    let version = "SELECT version FROM store_entities WHERE id = ?1";
    let version = conn.query_row(version, [schema.row_id], |row| row.get::<_, u32>(0));
    assert_eq!(version.unwrap(), 8);
}

#[test]
fn an_archive_index_needs_all_of_its_columns_and_goes_with_any_of_them() {
    let (store, dir) = store();
    let mut partial = archive_def(8);
    partial.attrs.retain(|attr| attr.name != "worker_id");
    store
        .define_entity(ARCHIVE, OWNER, &partial, false)
        .unwrap();
    assert_eq!(archive_indexes(&connect(&dir)), ["revision"]);

    let mut whole = archive_def(9);
    store.define_entity(ARCHIVE, OWNER, &whole, false).unwrap();
    assert_eq!(archive_indexes(&connect(&dir)), ["chronology", "revision"]);

    whole.version = 10;
    whole.attrs.retain(|attr| attr.name != "kind");
    store.define_entity(ARCHIVE, OWNER, &whole, true).unwrap();
    assert_eq!(archive_indexes(&connect(&dir)), ["revision"]);
}

#[test]
fn other_entities_get_no_archive_indexes() {
    let (store, dir) = store();
    store
        .define_entity(NS, OWNER, &archive_def(8), false)
        .unwrap();
    assert!(archive_indexes(&connect(&dir)).is_empty());
}

fn warm_up(conn: &Connection, namespace: &str, def: &EntityDef) -> Option<WarmUp> {
    archive_index_warm_up(&mut SqliteExec(conn), namespace, def).unwrap()
}

fn put_entries(store: &PluginDataStore, count: i64) {
    let entries: Vec<_> = (1..=count)
        .map(|revision| {
            Mutation::put("agent_run_entry")
                .set("run_id", "r")
                .set("revision", revision)
                .build()
        })
        .collect();
    store.apply(ARCHIVE, &entries).unwrap();
}

/// A version 7 archive of `count` entries, as an older server leaves it.
fn version_7_archive(count: i64) -> (PluginDataStore, tempfile::TempDir) {
    let (store, dir) = store();
    let def = archive_def(7);
    store.define_entity(ARCHIVE, OWNER, &def, false).unwrap();
    let conn = connect(&dir);
    declare_version_7(&conn, &schema(&conn, &def));
    if count > 0 {
        put_entries(&store, count);
    }
    (store, dir)
}

#[test]
fn the_warm_up_reads_every_row_only_while_an_archive_index_is_missing() {
    let (store, dir) = version_7_archive(0);
    let conn = connect(&dir);
    let def = archive_def(8);
    assert!(
        warm_up(&conn, ARCHIVE, &def).is_none(),
        "nothing to read yet"
    );
    put_entries(&store, 10);

    let read = warm_up(&conn, ARCHIVE, &def).unwrap();
    // The table's own rows, including the columns stored after the text.
    assert!(read.sql.contains("worker_id"), "{}", read.sql);
    let table = schema(&conn, &def).table();
    let ids = vec![DataValue::Int(1), DataValue::Int(10)];
    assert_eq!(
        plan(&conn, (read.sql.clone(), ids)),
        format!("SEARCH {table} USING INTEGER PRIMARY KEY (rowid>? AND rowid<?)")
    );
    for count in [1, 3, 10, 256] {
        let ids: Vec<_> = read
            .slices(count)
            .flat_map(|(from, to)| from..=to)
            .collect();
        assert_eq!(ids, (1..=10).collect::<Vec<_>>(), "{count} slices");
        assert!(read.slices(count).count() <= count as usize);
    }
    assert!(warm_up(&conn, NS, &def).is_none());
    assert!(warm_up(&conn, ARCHIVE, &archive_def(7)).is_none());

    store.define_entity(ARCHIVE, OWNER, &def, false).unwrap();
    assert!(warm_up(&conn, ARCHIVE, &def).is_none());
}

#[test]
fn preparing_an_archive_needs_no_write_lock_and_changes_nothing() {
    let (_store, dir) = version_7_archive(10);
    let writer = connect(&dir);
    writer.execute_batch("BEGIN IMMEDIATE").unwrap();
    let built = archive_index_pages(&writer);
    let backend = SqlitePluginDataBackend::new(dir.path());
    assert!(backend.warm_up(ARCHIVE, &archive_def(8)).unwrap());
    assert_eq!(archive_index_pages(&writer), built);
    writer.execute_batch("ROLLBACK").unwrap();

    let empty = tempfile::tempdir().unwrap();
    SqlitePluginDataBackend::new(empty.path()).prepare_entity(ARCHIVE, &archive_def(8));
    assert_eq!(std::fs::read_dir(empty.path()).unwrap().count(), 0);
}

/// Records the calls of one declaration, and whether the store's lock was free during each.
#[derive(Default)]
struct Recording {
    store: std::sync::OnceLock<std::sync::Weak<PluginDataStore>>,
    calls: std::sync::Mutex<Vec<(&'static str, bool)>>,
}

impl Recording {
    fn record(&self, call: &'static str) {
        let store = self.store.get().unwrap().upgrade().unwrap();
        let free = store.operation.try_lock().is_ok();
        self.calls.lock().unwrap().push((call, free));
    }
}

impl PluginDataBackend for Recording {
    fn prepare_entity(&self, _: &str, _: &EntityDef) {
        self.record("prepare");
    }
    fn define_entity(
        &self,
        _: &str,
        _: &str,
        _: &EntityDef,
        _: bool,
    ) -> Result<DataSchemaInfo, DataError> {
        self.record("define");
        Err(DataError::Storage("recorded".into()))
    }
    fn catalog(&self, _: Option<&str>) -> Result<Vec<DataEntityInfo>, DataError> {
        unreachable!()
    }
    fn fetch(&self, _: &str, _: &FetchRequest) -> Result<DataRows, DataError> {
        unreachable!()
    }
    fn count(&self, _: &str, _: &FetchRequest) -> Result<u64, DataError> {
        unreachable!()
    }
    fn apply(&self, _: &str, _: &[Mutation]) -> Result<ApplyReport, DataError> {
        unreachable!()
    }
}

#[test]
fn an_entity_is_prepared_before_its_declaration_takes_the_stores_lock() {
    let backend = std::sync::Arc::new(Recording::default());
    let store = std::sync::Arc::new(PluginDataStore::from_backend(backend.clone()));
    backend
        .store
        .set(std::sync::Arc::downgrade(&store))
        .unwrap();
    let declared = store.define_entity(ARCHIVE, OWNER, &archive_def(8), false);
    assert!(declared.is_err());
    assert_eq!(
        *backend.calls.lock().unwrap(),
        [("prepare", true), ("define", false)]
    );
}
