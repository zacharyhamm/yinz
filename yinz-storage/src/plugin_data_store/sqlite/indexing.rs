//! Builds the archive indexes that a declaration leaves out because the table already has rows.
//!
//! SQLite builds an index in one transaction, which reads the whole table while every other writer
//! waits, in this server and in the others that share the file. A large archive takes seconds to
//! minutes to read from disk, and a write gives up after five seconds. So this reads the table
//! first, without any lock, which leaves only work on cached pages for the transaction. An archive
//! that does not stay cached would still take too long, so the transaction has a time limit. When
//! it runs out, the store keeps the indexes it had, and the next server to start tries again.
//!
//! The limit cannot interrupt SQLite while it drops the index that a new one replaces, which reads
//! all of that index. So this reads the old index too, and does not begin the transaction unless
//! that turns out to be quick.

use std::fs::{File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

use rusqlite::{Connection, OpenFlags, TransactionBehavior};
use yinz_types::plugin_data::{DataError, DataValue, EntityDef};

use super::SqliteExec;
use crate::plugin_data_store::ddl::{
    archive_read, missing_archive_indexes, ArchiveRead, MissingIndex,
};
use crate::plugin_data_store::executor::Executor;
use crate::plugin_data_store::sql::{storage_err, SqlContext};

/// Threads that read the archive. A cold read of one is mostly random, which a solid-state disk
/// answers several times faster in parallel.
const READERS: usize = 8;
/// Rows differ in size, so readers take one of these at a time instead of an equal share each.
const SLICES: i64 = 256;
/// Other writers wait five seconds for the write lock. Some of that is left for the steps that
/// cannot be interrupted, such as the commit, and for a disk that is slower than it was just before.
const LIMITS: Limits = Limits {
    lock: Duration::from_secs(3),
    drop: Duration::from_secs(1),
};
/// SQLite instructions between two looks at the clock: a few hundred rows of a build.
const CLOCK_INTERVAL: i32 = 1000;

/// How long the steps that keep other writers waiting may take.
#[derive(Debug, Clone, Copy)]
pub(in crate::plugin_data_store) struct Limits {
    /// Holding the write lock for one index.
    pub(in crate::plugin_data_store) lock: Duration,
    /// Dropping the index that it replaces, which is part of that. Estimated before the lock is
    /// taken, because it cannot be interrupted.
    pub(in crate::plugin_data_store) drop: Duration,
}

/// What became of the missing indexes.
#[derive(Debug, PartialEq, Eq)]
pub(in crate::plugin_data_store) enum Outcome {
    /// None is missing now. Says how many this built.
    Complete(usize),
    /// One needed the write lock for longer than the limits allow. It was rolled back, or not begun
    /// if dropping the index that it replaces would take too long.
    OutOfTime,
}

/// Build the archive indexes that `def` calls for, without waiting for them.
pub(super) fn start(db_path: &Path, namespace: &str, def: &EntityDef) -> io::Result<()> {
    let (db_path, namespace, def) = (db_path.to_owned(), namespace.to_owned(), def.clone());
    thread::Builder::new()
        .name("plugin-data-index".into())
        .spawn(move || {
            let started = Instant::now();
            match build_missing(&db_path, &namespace, &def, LIMITS) {
                Ok(Outcome::Complete(0)) => {},
                Ok(Outcome::Complete(_)) => {
                    log::info!("indexed `{}`, elapsed={:?}", def.name, started.elapsed())
                },
                Ok(Outcome::OutOfTime) => log::warn!(
                    "gave up indexing `{}`, which would block other writers for too long: there may \
                     be too little free memory to cache it. Conversations stay slower to open. The \
                     next server to start tries again",
                    def.name
                ),
                Err(error) => log::warn!(
                    "cannot index `{}`; the next server to start tries again: {error}",
                    def.name
                ),
            }
        })
        .map(drop)
}

/// Build the archive indexes that `def` calls for, holding the write lock for each no longer than
/// about what `limits` allows.
pub(in crate::plugin_data_store) fn build_missing(
    db_path: &Path,
    namespace: &str,
    def: &EntityDef,
    limits: Limits,
) -> Result<Outcome, DataError> {
    // One server at a time. Together they would read the same rows, and builds that run out of
    // time one after another would keep a writer waiting for longer than one does.
    let _turn = wait_for_turn(db_path)
        .map_err(|e| storage_err("failed to lock the archive for indexing", e))?;
    let mut conn = open(db_path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    let missing = missing_archive_indexes(&mut SqliteExec(&conn), namespace, def)?;
    if let Some(read) = archive_read(&mut SqliteExec(&conn), &missing)? {
        let started = Instant::now();
        log::info!(
            "reading `{}` to index it, database_bytes={}",
            def.name,
            std::fs::metadata(db_path).map_or(0, |file| file.len())
        );
        let name = || thread::Builder::new().name("plugin-data-read".into());
        match read_rows(db_path, &read, name) {
            Ok(_) => log::info!("read `{}`, elapsed={:?}", def.name, started.elapsed()),
            // The build may still finish in time without this.
            Err(error) => log::warn!("cannot read `{}` before indexing it: {error}", def.name),
        }
    }

    // As for the store's own connection: the commit must not wait for the disk under the lock.
    conn.pragma_update(None, "synchronous", "NORMAL")
        .ctx("failed to set synchronous")?;
    let mut built = 0;
    loop {
        let missing = missing_archive_indexes(&mut SqliteExec(&conn), namespace, def)?;
        if let Some(index) = missing.first()
            && !drops_within(&conn, index, limits.drop)?
        {
            return Ok(Outcome::OutOfTime);
        }
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .ctx("failed to begin an indexing transaction")?;
        let started = Instant::now();
        // Look again under the lock, in case the schema changed meanwhile.
        let missing = missing_archive_indexes(&mut SqliteExec(&tx), namespace, def)?;
        let Some(index) = missing.first() else {
            return Ok(Outcome::Complete(built));
        };
        tx.progress_handler(
            CLOCK_INTERVAL,
            Some(move || started.elapsed() >= limits.lock),
        );
        let created = index.create(&mut SqliteExec(&tx));
        // The rollback or commit must run to its end.
        tx.progress_handler(0, None::<fn() -> bool>);
        match created {
            Err(_) if started.elapsed() >= limits.lock => return Ok(Outcome::OutOfTime),
            created => created?,
        }
        tx.commit().ctx("failed to commit an archive index")?;
        log::info!(
            "built an index of `{}`, lock_held={:?}",
            def.name,
            started.elapsed()
        );
        built += 1;
    }
}

/// Whether SQLite can drop the index that `index` replaces in less than about `limit`, or there is
/// none.
///
/// Dropping an index reads its pages one after another, which this does first, without any lock.
/// The second time measures whether they stayed cached, unless the disk alone was quick enough.
fn drops_within(
    conn: &Connection,
    index: &MissingIndex,
    limit: Duration,
) -> Result<bool, DataError> {
    let exec = &mut SqliteExec(conn);
    let Some(read) = index.replaced_index_read(exec)? else {
        return Ok(true);
    };
    for _ in 0..2 {
        let started = Instant::now();
        exec.query_i64(&read, &[])?;
        let elapsed = started.elapsed();
        log::info!("read the index to replace, elapsed={elapsed:?}");
        if elapsed < limit {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The file that a server locks while it indexes the archive. It is never removed, because all
/// servers must lock the same one.
pub(in crate::plugin_data_store) fn turn_path(db_path: &Path) -> PathBuf {
    db_path.with_extension("db-indexing")
}

/// Wait until no other server is indexing the archive. Dropping the file ends this one's turn.
fn wait_for_turn(db_path: &Path) -> io::Result<File> {
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(turn_path(db_path))?;
    while let Err(error) = file.lock() {
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
    Ok(file)
}

/// Read every row of `read` into the page cache, on this thread and on up to seven more made by
/// `builder`. Returns how many indexed values the rows have.
pub(in crate::plugin_data_store) fn read_rows(
    db_path: &Path,
    read: &ArchiveRead,
    builder: impl Fn() -> thread::Builder,
) -> Result<i64, DataError> {
    let slices = Mutex::new(read.slices(SLICES));
    let next = || slices.lock().ok().and_then(|mut slices| slices.next());
    let read_slices = || {
        let conn = open(db_path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        let mut values = 0;
        while let Some((from, to)) = next() {
            let ids = [DataValue::Int(from), DataValue::Int(to)];
            values += SqliteExec(&conn).query_i64(&read.sql, &ids)?;
        }
        Ok(values)
    };
    thread::scope(|scope| {
        // The system can refuse a thread. The read then takes longer with those there are.
        let helpers: Vec<_> = (1..READERS)
            .map_while(|_| builder().spawn_scoped(scope, read_slices).ok())
            .collect();
        let own = read_slices();
        helpers.into_iter().fold(own, |total, helper| {
            let values = helper
                .join()
                .unwrap_or_else(|_| Err(DataError::Storage("an archive reader panicked".into())));
            Ok(total? + values?)
        })
    })
}

/// One more connection to an existing store.
fn open(db_path: &Path, access: OpenFlags) -> Result<Connection, DataError> {
    let conn = Connection::open_with_flags(db_path, access | OpenFlags::SQLITE_OPEN_NO_MUTEX)
        .with_ctx(|| format!("failed to open {:?} for indexing", db_path))?;
    conn.busy_timeout(Duration::from_secs(5))
        .ctx("failed to set busy timeout")?;
    Ok(conn)
}
