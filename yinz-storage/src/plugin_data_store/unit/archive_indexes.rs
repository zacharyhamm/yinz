use super::*;
use crate::plugin_data_store::{
    ddl::{archive_read, drop_archive_indexes, missing_archive_indexes, ArchiveRead},
    executor::Executor,
    query::{build_count_sql, build_fetch_sql},
    schema::EntitySchema,
    sqlite::{
        dialect::SQLITE,
        indexing::{build_missing, read_rows, thread_work, turn_path, Limits, Outcome},
        SqliteExec,
    },
    value::SqlValue,
};
use rusqlite::Connection;
use std::path::PathBuf;
use std::sync::LazyLock;
use std::time::{Duration, Instant};
use yinz_types::agent::history::{Cursor, Range};

const ARCHIVE: &str = "shared:yinz";

/// A limit that no build here reaches.
const AMPLE: Duration = Duration::from_secs(60);

/// The clock of a thread that never waits, as when the whole archive is cached.
fn always_working() -> Duration {
    static START: LazyLock<Instant> = LazyLock::new(Instant::now);
    START.elapsed()
}

/// The clock of a thread that only waits, as when the disk has to deliver every page.
fn always_waiting() -> Duration {
    Duration::ZERO
}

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

fn db_path(dir: &tempfile::TempDir) -> PathBuf {
    dir.path().join("plugin-data.db")
}

fn connect(dir: &tempfile::TempDir) -> Connection {
    Connection::open(db_path(dir)).unwrap()
}

/// Declare the archive, and wait for the indexes that the declaration leaves to another thread.
fn declare_and_index(store: &PluginDataStore, dir: &tempfile::TempDir, def: &EntityDef) {
    store.define_entity(ARCHIVE, OWNER, def, false).unwrap();
    wait_for_indexes(&connect(dir), def);
}

/// The indexes are built by a thread that reports to nothing but the database.
fn wait_for_indexes(conn: &Connection, def: &EntityDef) {
    let deadline = Instant::now() + yinz_test_support::default_timeout();
    while missing(conn, ARCHIVE, def) != 0 {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for the archive indexes, have {:?}",
            archive_index_pages(conn)
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn missing(conn: &Connection, namespace: &str, def: &EntityDef) -> usize {
    missing_archive_indexes(&mut SqliteExec(conn), namespace, def)
        .unwrap()
        .len()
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
        declare_and_index(&store, &dir, &def);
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
    assert_eq!(missing(&conn, ARCHIVE, &def), 0);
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

/// What indexing the archive for `def` reads first.
fn read_before(conn: &Connection, def: &EntityDef) -> Option<ArchiveRead> {
    let exec = &mut SqliteExec(conn);
    let missing = missing_archive_indexes(exec, ARCHIVE, def).unwrap();
    archive_read(exec, &missing).unwrap()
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
fn the_archive_is_read_whole_only_while_an_index_is_missing() {
    let (store, dir) = version_7_archive(0);
    let conn = connect(&dir);
    let def = archive_def(8);
    assert!(read_before(&conn, &def).is_none(), "nothing to read yet");
    put_entries(&store, 10);

    let read = read_before(&conn, &def).unwrap();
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
    assert_eq!(missing(&conn, NS, &def), 0);
    assert_eq!(missing(&conn, ARCHIVE, &archive_def(7)), 0);

    declare_and_index(&store, &dir, &def);
    assert!(read_before(&conn, &def).is_none());
}

#[test]
fn the_archive_is_read_without_the_write_lock_and_without_any_thread_the_system_refuses() {
    let (_store, dir) = version_7_archive(10);
    let writer = connect(&dir);
    writer.execute_batch("BEGIN IMMEDIATE").unwrap();
    let read = read_before(&writer, &archive_def(8)).unwrap();
    // Two of the indexed columns have a value in every row.
    let whole = Ok(20);
    let builder = std::thread::Builder::new;
    assert_eq!(read_rows(&db_path(&dir), &read, builder), whole);
    // No address space has room for this stack.
    let refused = || builder().stack_size(1 << 60);
    assert!(refused().spawn(|| {}).is_err());
    assert_eq!(read_rows(&db_path(&dir), &read, refused), whole);
}

#[test]
fn a_declaration_does_not_wait_for_the_archive_to_be_indexed() {
    let (store, dir) = version_7_archive(10);
    let conn = connect(&dir);
    let old = archive_index_pages(&conn);
    // Another server's turn to index it lasts for as long as it needs.
    let turn = std::fs::File::create(turn_path(&db_path(&dir))).unwrap();
    turn.lock().unwrap();
    let def = archive_def(8);
    store.define_entity(ARCHIVE, OWNER, &def, false).unwrap();
    // The store serves the new version with the old index meanwhile.
    assert_eq!(archive_index_pages(&conn), old);
    let request = FetchRequest::entity(&def.name);
    assert_eq!(store.count(ARCHIVE, &request).unwrap(), 10);
    put_entries(&store, 1);
    drop(turn);

    wait_for_indexes(&conn, &def);
    assert_eq!(archive_indexes(&conn), ["chronology", "revision"]);
    assert_eq!(store.count(ARCHIVE, &request).unwrap(), 11);
}

#[test]
fn an_index_that_takes_too_long_leaves_the_old_one_and_the_write_lock() {
    let (store, dir) = version_7_archive(1000);
    let conn = connect(&dir);
    let old = archive_index_pages(&conn);
    let def = archive_def(8);
    let build = |lock| {
        let limits = Limits {
            lock,
            drop: AMPLE,
            work: always_waiting,
        };
        build_missing(&db_path(&dir), ARCHIVE, &def, Some(limits))
    };
    assert_eq!(build(Duration::ZERO), Ok(Outcome::OutOfTime));
    assert_eq!(archive_index_pages(&conn), old);
    conn.execute_batch("PRAGMA busy_timeout=0; BEGIN IMMEDIATE; ROLLBACK")
        .unwrap();

    // The next server to start has the time.
    assert_eq!(build(AMPLE), Ok(Outcome::Complete(1)));
    assert_ne!(archive_index_pages(&conn), old);
    assert_eq!(build(AMPLE), Ok(Outcome::Complete(0)));
    let request = FetchRequest::entity(&def.name);
    assert_eq!(store.count(ARCHIVE, &request).unwrap(), 1000);
}

/// SQLite cannot be interrupted while it drops an index, so the time limit alone would let a large
/// one block other writers for longer than they wait.
#[test]
fn an_index_that_would_take_too_long_to_drop_is_kept_without_taking_the_write_lock() {
    let (_store, dir) = version_7_archive(1000);
    let conn = connect(&dir);
    let old = archive_index_pages(&conn);
    let def = archive_def(8);
    let no_time_to_drop = Limits {
        lock: AMPLE,
        drop: Duration::ZERO,
        work: always_waiting,
    };
    let build = || build_missing(&db_path(&dir), ARCHIVE, &def, Some(no_time_to_drop));
    // Taking the lock from this writer would fail.
    conn.execute_batch("BEGIN IMMEDIATE").unwrap();
    assert_eq!(build(), Ok(Outcome::OutOfTime));
    conn.execute_batch("ROLLBACK").unwrap();
    assert_eq!(archive_index_pages(&conn), old);

    // An index that replaces none has nothing to drop.
    drop_archive_indexes(&mut SqliteExec(&conn), ARCHIVE, &schema(&conn, &def)).unwrap();
    assert_eq!(build(), Ok(Outcome::Complete(2)));
}

/// The estimate stands for the drop only if it reads the same pages, and nothing else.
#[test]
fn the_time_to_drop_an_index_is_estimated_from_that_index_alone() {
    let (_store, dir) = version_7_archive(10);
    let conn = connect(&dir);
    let def = archive_def(8);
    let exec = &mut SqliteExec(&conn);
    let missing = missing_archive_indexes(exec, ARCHIVE, &def).unwrap();
    let read = missing[0].replaced_index_read(exec).unwrap().unwrap();
    assert_eq!(exec.query_i64(&read, &[]).unwrap(), 10);
    let table = schema(&conn, &def).table();
    assert_eq!(
        plan(&conn, (read, Vec::new())),
        format!("SCAN {table} USING COVERING INDEX {table}_archive_chronology")
    );
}

/// However much memory is free, a server cannot index such an archive in time. Trying again would
/// hold up every other writer for nothing at each start.
#[test]
fn an_archive_too_large_to_index_in_time_is_not_tried_again_until_someone_asks() {
    for (lock, drop) in [(Duration::ZERO, AMPLE), (AMPLE, Duration::ZERO)] {
        let (store, dir) = version_7_archive(1000);
        let conn = connect(&dir);
        let old = archive_index_pages(&conn);
        let def = archive_def(8);
        let build = |lock, drop| {
            let limits = Limits {
                lock,
                drop,
                work: always_working,
            };
            build_missing(&db_path(&dir), ARCHIVE, &def, Some(limits))
        };
        assert_eq!(build(lock, drop), Ok(Outcome::TooLarge));
        // The next server does not even need the write lock, which it could not take here.
        conn.execute_batch("PRAGMA busy_timeout=0; BEGIN IMMEDIATE")
            .unwrap();
        assert_eq!(build(AMPLE, AMPLE), Ok(Outcome::TooLarge));
        conn.execute_batch("ROLLBACK").unwrap();
        assert_eq!(archive_index_pages(&conn), old);

        let backend = SqlitePluginDataBackend::new(dir.path());
        assert_eq!(backend.index_archive_without_limits(&def), Ok(1));
        assert_ne!(archive_index_pages(&conn), old);
        assert_eq!(backend.index_archive_without_limits(&def), Ok(0));
        assert_eq!(build(lock, drop), Ok(Outcome::Complete(0)));
        let request = FetchRequest::entity(&def.name);
        assert_eq!(store.count(ARCHIVE, &request).unwrap(), 1000);
    }
}

/// A later version can define an index that is quicker to build.
#[test]
fn a_record_of_another_index_does_not_keep_the_archive_from_being_indexed() {
    let (_store, dir) = version_7_archive(10);
    std::fs::write(turn_path(&db_path(&dir)), "CREATE INDEX \"other\"").unwrap();
    let limits = Limits {
        lock: AMPLE,
        drop: AMPLE,
        work: always_working,
    };
    assert_eq!(
        build_missing(&db_path(&dir), ARCHIVE, &archive_def(8), Some(limits)),
        Ok(Outcome::Complete(1))
    );
}

#[test]
fn a_thread_that_waits_is_not_working() {
    let before = thread_work();
    std::thread::sleep(Duration::from_millis(200));
    assert!(thread_work() - before < Duration::from_millis(100));
    let deadline = Instant::now() + yinz_test_support::default_timeout();
    while thread_work() == before {
        assert!(Instant::now() < deadline, "the clock stands still");
    }
}

#[test]
fn indexing_on_request_needs_an_existing_database_and_creates_none() {
    let dir = tempfile::tempdir().unwrap();
    let backend = SqlitePluginDataBackend::new(dir.path());
    assert!(backend
        .index_archive_without_limits(&archive_def(8))
        .is_err());
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
}
