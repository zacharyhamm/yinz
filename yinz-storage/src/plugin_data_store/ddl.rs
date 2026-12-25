//! The DDL behind an entity: its table, its secondary indexes, and its full-text index.
//!
//! Tables and indexes use standard SQL; full-text index syntax comes
//! from the dialect.

use std::collections::BTreeSet;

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

/// The builtin archive's namespace and entity, whose two orderings have physical indexes of their
/// own.
pub(super) const ARCHIVE_NAMESPACE: &str = "shared:yinz";
const ARCHIVE_ENTITY: &str = "agent_run_entry";

pub(super) fn is_archive(namespace: &str, entity: &str) -> bool {
    (namespace, entity) == (ARCHIVE_NAMESPACE, ARCHIVE_ENTITY)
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
    /// Its name on `table`.
    fn name(&self, table: &str) -> String {
        format!("{table}_archive_{}", self.suffix)
    }

    /// The statement that creates it, which SQLite also keeps as its definition.
    fn definition(&self, table: &str) -> String {
        format!(
            "CREATE INDEX {} ON {} ({})",
            quote_ident(&self.name(table)),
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

    /// Create it on `table`, in place of any index of its name with an older definition.
    fn replace(&self, exec: &mut dyn Executor, table: &str) -> Result<(), DataError> {
        self.drop(exec, table)?;
        exec.execute_batch(&self.definition(table))
            .context("failed to create an archive ordering index")
    }

    fn drop(&self, exec: &mut dyn Executor, table: &str) -> Result<(), DataError> {
        exec.execute_batch(&format!(
            "DROP INDEX IF EXISTS {}",
            quote_ident(&self.name(table))
        ))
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

/// Create the archive indexes that a declaration calls for, if its table is still empty.
///
/// Over stored rows an index takes as long to build as the table takes to read, with every other
/// writer waiting. The backend builds those after the declaration, from [`missing_archive_indexes`].
pub(super) fn create_archive_indexes(
    exec: &mut dyn Executor,
    namespace: &str,
    schema: &EntitySchema,
) -> Result<(), DataError> {
    let table = schema.table();
    for index in archive_indexes(namespace, &schema.def) {
        if !index.is_built(exec, &table)? && last_row(exec, &table)? == 0 {
            index.replace(exec, &table)?;
        }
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

/// The highest row id of `table`, or 0 if it has no rows.
fn last_row(exec: &mut dyn Executor, table: &str) -> Result<i64, DataError> {
    let table = quote_ident(table);
    exec.query_i64(
        &format!("SELECT COALESCE(MAX(\"id\"), 0) FROM {table}"),
        &[],
    )
}

/// An archive index that a declared table does not have yet.
pub(super) struct MissingIndex {
    index: &'static ArchiveIndex,
    table: String,
}

impl MissingIndex {
    /// The statement that creates it.
    pub(super) fn definition(&self) -> String {
        self.index.definition(&self.table)
    }

    pub(super) fn create(&self, exec: &mut dyn Executor) -> Result<(), DataError> {
        self.index.replace(exec, &self.table)
    }

    /// A query that reads every page of the index that [`Self::create`] drops, in the order that
    /// SQLite visits them to drop it, or `None` when there is no such index.
    pub(super) fn replaced_index_read(
        &self,
        exec: &mut dyn Executor,
    ) -> Result<Option<String>, DataError> {
        let name = self.index.name(&self.table);
        let replaced = exec.query_i64(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name = ?1",
            &[DataValue::Text(name.clone())],
        )?;
        // Every index has the row id. COUNT(*) could be answered from any other index.
        Ok((replaced != 0).then(|| {
            format!(
                "SELECT COUNT(\"id\") FROM {} INDEXED BY {}",
                quote_ident(&self.table),
                quote_ident(&name)
            )
        }))
    }
}

/// The archive indexes that `def` calls for and its stored table has the columns for, but not yet
/// the index.
pub(super) fn missing_archive_indexes(
    exec: &mut dyn Executor,
    namespace: &str,
    def: &EntityDef,
) -> Result<Vec<MissingIndex>, DataError> {
    let mut missing = Vec::new();
    if !is_archive(namespace, &def.name) {
        return Ok(missing);
    }
    let Some(stored) = load_entity(exec, namespace, &def.name)? else {
        return Ok(missing);
    };
    let table = stored.table();
    for index in archive_indexes(namespace, def) {
        // Another server's declaration may have removed a column since this one.
        let has_columns = index.columns.iter().all(|c| stored.attr(c).is_some());
        if has_columns && !index.is_built(exec, &table)? {
            missing.push(MissingIndex {
                index,
                table: table.clone(),
            });
        }
    }
    Ok(missing)
}

/// A read of every row that the missing archive indexes will cover.
pub(super) struct ArchiveRead {
    /// Reads the rows whose ids are from `?1` to `?2`, and counts their indexed values.
    pub(super) sql: String,
    /// The first and last row ids.
    pub(super) rows: (i64, i64),
}

impl ArchiveRead {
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

/// What to read before creating `missing`, or `None` when there is nothing to read.
pub(super) fn archive_read(
    exec: &mut dyn Executor,
    missing: &[MissingIndex],
) -> Result<Option<ArchiveRead>, DataError> {
    let Some(MissingIndex { table, .. }) = missing.first() else {
        return Ok(None);
    };
    let last = last_row(exec, table)?;
    if last == 0 {
        return Ok(None);
    }
    let table = quote_ident(table);
    let first = exec.query_i64(&format!("SELECT MIN(\"id\") FROM {table}"), &[])?;
    let columns: BTreeSet<&str> = missing
        .iter()
        .flat_map(|missing| missing.index.columns.iter().copied())
        .collect();
    let counts: Vec<String> = columns
        .into_iter()
        .map(|column| format!("COUNT({})", quote_ident(column)))
        .collect();
    Ok(Some(ArchiveRead {
        // NOT INDEXED, or another index could answer it without reading the table.
        sql: format!(
            "SELECT {} FROM {table} NOT INDEXED WHERE \"id\" BETWEEN ?1 AND ?2",
            counts.join(" + ")
        ),
        rows: (first, last),
    }))
}
