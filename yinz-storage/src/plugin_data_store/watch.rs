//! Standing fetches, and telling a real change from the same rows written again.

use std::collections::BTreeSet;
use yinz_types::internal_ids::DataWatchId;

use yinz_types::internal_ids::{ClientId, PluginId};
use yinz_types::plugin_data::{
    DataError, DataRows, DataValue, DataWatchHandle, FetchRequest, WatchMode,
};

/// A standing fetch, and what its results looked like the last time anyone checked.
#[derive(Debug, Clone)]
struct Watch {
    watch_id: DataWatchId,
    /// The server's `PluginId`, kept as its underlying type so that this module needs nothing from
    /// `yinz-server`.
    plugin_id: PluginId,
    client_id: ClientId,
    namespace: String,
    entity: String,
    request: FetchRequest,
    last_digest: u64,
}

/// Every watch registered in this process, and the id to hand the next one.
///
/// The store holds this registry under its operation lock. A reloaded plugin
/// registers again, so watches need no persistence.
#[derive(Debug)]
pub(super) struct WatchRegistry {
    watches: Vec<Watch>,
    next_id: DataWatchId,
    pub(super) external_version: Option<u64>,
}

impl WatchRegistry {
    pub(super) fn new() -> Self {
        WatchRegistry {
            watches: Vec::new(),
            next_id: DataWatchId::new(1),
            external_version: None,
        }
    }

    /// Register a standing fetch and return its current results.
    pub(super) fn register(
        &mut self,
        namespace: &str,
        plugin_id: PluginId,
        client_id: ClientId,
        request: FetchRequest,
        rows: DataRows,
    ) -> Result<DataWatchHandle, DataError> {
        let watch_id = self.next_id;
        self.next_id = DataWatchId::new(watch_id.get().checked_add(1).ok_or_else(|| {
            DataError::Storage("plugin data watch identities exhausted".to_owned())
        })?);
        self.watches.push(Watch {
            watch_id,
            plugin_id,
            client_id,
            namespace: namespace.to_owned(),
            entity: request.entity.clone(),
            request,
            last_digest: digest_rows(&rows),
        });
        Ok(DataWatchHandle { watch_id, rows })
    }

    /// Cancel a watch. A plugin may only cancel its own.
    pub(super) fn unregister(
        &mut self,
        plugin_id: PluginId,
        watch_id: DataWatchId,
    ) -> Result<(), DataError> {
        let before = self.watches.len();
        self.watches
            .retain(|w| !(w.watch_id == watch_id && w.plugin_id == plugin_id));
        if self.watches.len() == before {
            return Err(DataError::InvalidQuery(format!(
                "watch {} is not registered by this plugin",
                watch_id
            )));
        }
        Ok(())
    }

    /// Drop every watch belonging to a plugin, for when it unloads.
    pub(super) fn drop_for_plugin(&mut self, plugin_id: PluginId) {
        self.watches.retain(|w| w.plugin_id != plugin_id);
    }

    /// Re-run every watch a write to these entities could have affected, and report the ones whose
    /// results actually changed.
    ///
    /// Comparing a digest rather than reporting unconditionally is what makes an idempotent write
    /// silent — a plugin that re-puts the same row does not wake every watcher.
    pub(super) fn refresh(
        &mut self,
        affected: Option<(&str, &BTreeSet<String>)>,
        mut fetch: impl FnMut(&str, &FetchRequest) -> Result<DataRows, DataError>,
    ) -> Vec<WatchChange> {
        let mut changes = Vec::new();
        for watch in &mut self.watches {
            if affected.is_some_and(|(namespace, entities)| {
                watch.namespace != namespace || !entities.contains(&watch.entity)
            }) {
                continue;
            }
            // A watch whose entity has since been dropped, or whose fetch has become invalid, is
            // skipped rather than failing the write that triggered this.
            let Ok(rows) = fetch(&watch.namespace, &watch.request) else {
                continue;
            };
            let digest = digest_rows(&rows);
            if digest == watch.last_digest {
                continue;
            }
            watch.last_digest = digest;
            changes.push(WatchChange {
                watch_id: watch.watch_id,
                plugin_id: watch.plugin_id,
                client_id: watch.client_id,
                rows,
            });
        }
        changes
    }

    /// How many watches are registered.
    pub(super) fn count(&self) -> usize {
        self.watches.len()
    }
}

/// A watch whose results have changed, and the rows to send it.
#[derive(Debug, Clone, PartialEq)]
pub struct WatchChange {
    pub watch_id: DataWatchId,
    pub plugin_id: PluginId,
    pub client_id: ClientId,
    pub rows: DataRows,
}

/// Narrow a watch's fetch to just the `id` column when it only wants ids.
pub(super) fn apply_watch_mode(mut request: FetchRequest, mode: WatchMode) -> FetchRequest {
    if mode == WatchMode::Ids {
        request.select = vec!["id".to_owned()];
    }
    request
}

/// A digest of a result set, for telling "changed" from "written again with the same values".
///
/// Use `Hash`'s length framing for variable-size values: a delimiter alone can also occur in a
/// blob and make different rows indistinguishable. Floats are hashed by their bit pattern.
pub(super) fn digest_rows(rows: &DataRows) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    rows.columns.hash(&mut hasher);
    rows.rows.len().hash(&mut hasher);
    for row in &rows.rows {
        row.len().hash(&mut hasher);
        for value in row {
            std::mem::discriminant(value).hash(&mut hasher);
            match value {
                DataValue::Null => {},
                DataValue::Int(i) => i.hash(&mut hasher),
                DataValue::Real(f) => f.to_bits().hash(&mut hasher),
                DataValue::Text(s) => s.hash(&mut hasher),
                DataValue::Bool(b) => b.hash(&mut hasher),
                DataValue::Blob(b) => b.hash(&mut hasher),
            }
        }
    }
    // Truncation is part of the result set: a watch whose rows were cut off and then were not is a
    // change worth reporting.
    rows.truncated.hash(&mut hasher);
    rows.next_cursor.hash(&mut hasher);
    hasher.finish()
}

#[cfg(test)]
#[path = "unit/watch.rs"]
mod tests;
