use crate::{ProjectStore, WriteError};
use project_data::{
    projects,
    store::{self, Backend},
};
use yinz_plugin_sdk::types::plugin_data::{DataValue, Mutation};

const CHUNK_BYTES: usize = 4 * 1024 * 1024;
const PROJECTS: &str = "projects";

#[derive(Debug, PartialEq, Eq)]
pub enum Import {
    /// A marker already covers the import.
    Skipped,
    Imported {
        projects: usize,
    },
}

impl ProjectStore<'_, '_> {
    pub fn import_legacy(&self) -> Result<Import, WriteError> {
        if self.host_id.is_empty() {
            return Err(WriteError::Failed(
                "legacy import requires the current host identity".into(),
            ));
        }
        let marker = store::import_marker_request(self.host_id, PROJECTS);
        let recorded = self.backend.fetch(&marker).map_err(WriteError::Failed)?;
        if !recorded.is_empty() {
            let claimed = recorded.rows.iter().any(|row| {
                matches!(recorded.get(row, "host_id"), Some(DataValue::Text(host)) if host == self.host_id.as_str())
            });
            if !claimed {
                // A legacy marker still covers the import if writing the host's claim fails.
                let _ = self
                    .backend
                    .apply(vec![store::import_marker_mutation(self.host_id, PROJECTS)]);
            }
            return Ok(Import::Skipped);
        }

        let mut bytes = Vec::new();
        loop {
            let chunk = self
                .backend
                .host
                .borrow_mut()
                .fs_read(projects::FILE, Some(CHUNK_BYTES), Some(bytes.len() as u64))
                .map_err(|error| {
                    WriteError::Failed(format!("reading {}: {error}", projects::FILE))
                })?;
            bytes.extend_from_slice(&chunk);
            if chunk.len() < CHUNK_BYTES {
                break;
            }
        }
        let projects = std::str::from_utf8(&bytes)
            .map(|text| projects::parse_legacy(text.as_bytes()))
            .unwrap_or_default();
        let mut mutations = vec![Mutation::AssertRows {
            entity: marker.entity,
            filter: marker
                .filter
                .ok_or_else(|| WriteError::Failed("import marker predicate is required".into()))?,
            rows: vec![],
        }];
        mutations.extend(projects.values().map(projects::to_mutation));
        mutations.push(store::import_marker_mutation(self.host_id, PROJECTS));
        self.backend.apply(mutations)?;
        Ok(Import::Imported {
            projects: projects.len(),
        })
    }
}
