//! The DDL behind an entity: its table, its secondary indexes, and its full-text index.
//!
//! Tables and indexes use standard SQL; full-text index syntax comes
//! from the dialect.

use yinz_types::plugin_data::{AttrDef, DataError, DataValue, EntityDef};

use super::executor::Executor;
use super::registry::{column_definition, load_entity};
use super::schema::EntitySchema;
use super::sql::{quote_ident, StoreContext};

/// Create the entity's table with the store's own columns and one per attribute, plus the
/// timestamp indexes every entity has because every list, sync and paginate query orders or
/// filters on them.
pub(super) fn create_table(
    exec: &mut dyn Executor,
    schema: &EntitySchema,
) -> Result<(), DataError> {
    let dialect = exec.dialect();
    let mut columns: Vec<String> = dialect.store_columns().to_vec();
    for attr in &schema.def.attrs {
        columns.push(column_definition(dialect, attr)?);
    }
    let table_q = quote_ident(&schema.table());
    exec.execute_batch(&format!("CREATE TABLE {table_q} ({});", columns.join(", ")))
        .with_context(|| format!("failed to create the table for `{}`", schema.def.name))?;
    let [created_idx, updated_idx] = schema.timestamp_indexes().map(|i| quote_ident(&i));
    exec.execute_batch(&format!(
        "CREATE INDEX {created_idx} ON {table_q}(created_at);
         CREATE INDEX {updated_idx} ON {table_q}(updated_at);"
    ))
    .context("failed to create the timestamp indexes")
}

/// Create whatever indexes `attr` declares. Returns whether anything was created.
pub(super) fn create_attr_indexes(
    exec: &mut dyn Executor,
    schema: &EntitySchema,
    attr: &AttrDef,
) -> Result<bool, DataError> {
    let table = quote_ident(&schema.table());
    let column = quote_ident(&attr.name);
    let create = |exec: &mut dyn Executor, unique: &str, name: String| {
        exec.execute_batch(&format!(
            "CREATE {unique}INDEX IF NOT EXISTS {} ON {table}({column});",
            quote_ident(&exec.dialect().index_name(&name))
        ))
    };

    let mut created = false;
    if attr.indexed {
        create(exec, "", schema.attr_index(&attr.name))
            .with_context(|| format!("failed to index `{}`", attr.name))?;
        created = true;
    }
    if attr.unique {
        create(exec, "UNIQUE ", schema.unique_index(&attr.name)).with_context(|| {
            format!(
                "failed to make `{}` unique (existing rows may already hold duplicates)",
                attr.name
            )
        })?;
        created = true;
    }
    Ok(created)
}

pub(super) fn drop_attr_indexes(
    exec: &mut dyn Executor,
    schema: &EntitySchema,
    attr: &str,
) -> Result<(), DataError> {
    exec.execute_batch(&format!(
        "DROP INDEX IF EXISTS {}; DROP INDEX IF EXISTS {};",
        quote_ident(&exec.dialect().index_name(&schema.attr_index(attr))),
        quote_ident(&exec.dialect().index_name(&schema.unique_index(attr)))
    ))
    .with_context(|| format!("failed to drop the indexes on `{}`", attr))
}

/// Remove the entity's full-text index, whether or not it has one.
///
/// Run before dropping a column because SQLite revalidates the full-text triggers.
pub(super) fn drop_full_text(
    exec: &mut dyn Executor,
    schema: &EntitySchema,
) -> Result<(), DataError> {
    let sql = exec.dialect().full_text_drop(schema);
    exec.execute_batch(&sql)
        .context("failed to clear the full-text index")
}

/// Drop and recreate the entity's full-text index, then backfill it.
///
/// Returns whether the entity has a full-text index at all.
pub(super) fn rebuild_full_text(
    exec: &mut dyn Executor,
    schema: &EntitySchema,
) -> Result<bool, DataError> {
    drop_full_text(exec, schema)?;
    let ft_attrs: Vec<&str> = schema
        .def
        .full_text_attrs()
        .into_iter()
        .map(|a| a.name.as_str())
        .collect();
    if ft_attrs.is_empty() {
        return Ok(false);
    }
    let sql = exec.dialect().full_text_create(schema, &ft_attrs);
    exec.execute_batch(&sql)
        .context("failed to build the full-text index")?;
    Ok(true)
}

/// The builtin archive's entity, whose two orderings have physical indexes of their own.
const ARCHIVE: (&str, &str) = ("shared:yinz", "agent_run_entry");

pub(super) fn is_archive(namespace: &str, entity: &str) -> bool {
    (namespace, entity) == ARCHIVE
}

/// A physical index over the archive. A definition without all of its columns goes without it.
struct ArchiveIndex {
    /// Ends the index's name.
    suffix: &'static str,
    /// The first entity version that has it.
    since: u32,
    columns: &'static [&'static str],
    /// The columns as the index orders them. The ascending row id matches the store's
    /// deterministic tie-breaker when scanning the newest rows first.
    key: &'static str,
}

/// One run's newest revisions.
const REVISION_INDEX: ArchiveIndex = ArchiveIndex {
    suffix: "revision",
    since: 7,
    columns: &["run_id", "revision"],
    key: "run_id, revision DESC, id ASC",
};

/// One run's conversation in order. The columns after the row id only decide which rows a history
/// read keeps. Without them, a page of prose looks up the table row of every tool call it skips,
/// and a count of tool calls can be planned over every row of one kind or attribution instead.
///
/// Version 7 had an index of this name without those columns. The name stays, so that a server
/// that still declares version 7 finds its index and leaves this one alone.
const CHRONOLOGY_INDEX: ArchiveIndex = ArchiveIndex {
    suffix: "chronology",
    since: 8,
    columns: &[
        "run_id",
        "created_at_ms",
        "revision",
        "kind",
        "attribution_resolved",
        "worker_id",
    ],
    key: "run_id, created_at_ms DESC, revision DESC, id ASC, kind, attribution_resolved, worker_id",
};

const ARCHIVE_INDEXES: [&ArchiveIndex; 2] = [&REVISION_INDEX, &CHRONOLOGY_INDEX];

impl ArchiveIndex {
    /// Its quoted name on `table`.
    fn name(&self, table: &str) -> String {
        quote_ident(&format!("{table}_archive_{}", self.suffix))
    }

    /// The statement that creates it, which SQLite also keeps as its definition.
    fn definition(&self, table: &str) -> String {
        format!(
            "CREATE INDEX {} ON {} ({})",
            self.name(table),
            quote_ident(table),
            self.key
        )
    }

    /// Whether `table` has this index with this definition, not only one of its name.
    fn is_built(&self, exec: &mut dyn Executor, table: &str) -> Result<bool, DataError> {
        let built = exec.query_i64(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND sql = ?1",
            &[DataValue::Text(self.definition(table))],
        )?;
        Ok(built != 0)
    }

    fn drop(&self, exec: &mut dyn Executor, table: &str) -> Result<(), DataError> {
        exec.execute_batch(&format!("DROP INDEX IF EXISTS {}", self.name(table)))
            .context("failed to drop an archive ordering index")
    }
}

/// Whether removing `attr` from an entity needs the archive indexes dropped first.
pub(super) fn archive_indexes_use(attr: &str) -> bool {
    ARCHIVE_INDEXES
        .iter()
        .any(|index| index.columns.contains(&attr))
}

/// The archive indexes that `def` calls for.
fn archive_indexes<'a>(
    namespace: &str,
    def: &'a EntityDef,
) -> impl Iterator<Item = &'static ArchiveIndex> + 'a {
    let archive = is_archive(namespace, &def.name);
    ARCHIVE_INDEXES.into_iter().filter(move |index| {
        archive
            && def.version >= index.since
            && index
                .columns
                .iter()
                .all(|column| def.attr_named(column).is_some())
    })
}

/// Create the archive indexes that the definition calls for, replacing any of an older definition.
pub(super) fn create_archive_indexes(
    exec: &mut dyn Executor,
    namespace: &str,
    schema: &EntitySchema,
) -> Result<(), DataError> {
    let table = schema.table();
    for index in archive_indexes(namespace, &schema.def) {
        if index.is_built(exec, &table)? {
            continue;
        }
        index.drop(exec, &table)?;
        exec.execute_batch(&index.definition(&table))
            .context("failed to create an archive ordering index")?;
    }
    Ok(())
}

/// Drop every archive index, so that a column they name can go.
pub(super) fn drop_archive_indexes(
    exec: &mut dyn Executor,
    namespace: &str,
    schema: &EntitySchema,
) -> Result<(), DataError> {
    if !is_archive(namespace, &schema.def.name) {
        return Ok(());
    }
    let table = schema.table();
    ARCHIVE_INDEXES
        .iter()
        .try_for_each(|index| index.drop(exec, &table))
}

/// A read of every row that an archive index still to be built will read.
pub(super) struct WarmUp {
    /// Reads the rows whose ids are from `?1` to `?2`, and returns one integer.
    pub(super) sql: String,
    /// The first and last row ids.
    pub(super) rows: (i64, i64),
}

impl WarmUp {
    /// The rows in up to `count` slices of adjacent ids.
    pub(super) fn slices(&self, count: i64) -> impl Iterator<Item = (i64, i64)> + Send {
        let (first, last) = self.rows;
        let step = (last - first) / count + 1;
        (0..count)
            .map(move |n| first + n * step)
            .take_while(move |from| *from <= last)
            .map(move |from| (from, last.min(from + step - 1)))
    }
}

/// What to read before declaring `def`, or `None` when that builds no archive index.
///
/// Building an index reads the whole table under the database's write lock. On a large archive that
/// is not in the page cache, the read outlasts the time other servers wait for that lock. Running
/// this first, without the lock, leaves only the build itself under it.
pub(super) fn archive_index_warm_up(
    exec: &mut dyn Executor,
    namespace: &str,
    def: &EntityDef,
) -> Result<Option<WarmUp>, DataError> {
    if !is_archive(namespace, &def.name) {
        return Ok(None);
    }
    let Some(existing) = load_entity(exec, namespace, &def.name)? else {
        return Ok(None);
    };
    let table = existing.table();
    let mut reads = Vec::new();
    for index in archive_indexes(namespace, def) {
        if !index.is_built(exec, &table)? {
            // A column that this declaration adds has nothing to read yet.
            let stored = index.columns.iter();
            reads.extend(
                stored
                    .filter(|column| existing.attr(column).is_some())
                    .map(|column| format!("COUNT({})", quote_ident(column))),
            );
        }
    }
    let table = quote_ident(&table);
    let mut row = |edge: &str| {
        exec.query_i64(
            &format!("SELECT COALESCE({edge}(\"id\"), 0) FROM {table}"),
            &[],
        )
    };
    let rows = (row("MIN")?, row("MAX")?);
    if reads.is_empty() || rows.1 == 0 {
        return Ok(None);
    }
    Ok(Some(WarmUp {
        // NOT INDEXED, or another index could answer it without reading the table.
        sql: format!(
            "SELECT {} FROM {table} NOT INDEXED WHERE \"id\" BETWEEN ?1 AND ?2",
            reads.join(" + ")
        ),
        rows,
    }))
}
