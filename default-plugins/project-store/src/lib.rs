//! Typed project registry and agent archive operations for a single SDK turn.

mod archive;
mod import;

pub use agent_proto::run_history::{EntryPage, Filter, Found};
pub use archive::{Predecessors, RunDetail, RunListing, Timeline};
pub use import::Import;
pub use project_data::projects::{Project, Registry};
pub use yinz_plugin_sdk::types::plugin_data::WriteError;

use project_data::{
    projects,
    store::{self, Backend},
};
use std::cell::{Cell, RefCell};
use yinz_plugin_sdk::types::internal_ids::HostId;
use yinz_plugin_sdk::types::plugin_data::{
    ApplyReport, DataRows, DataSchemaInfo, DataValue, DataWatchHandle, EntityDef, FetchRequest,
    Mutation, WatchMode,
};
use yinz_plugin_sdk::{Error, Host, PluginCommand, TypedReply};

/// Operations issued under the actor of the borrowed host turn.
pub struct ProjectStore<'turn, 'host> {
    backend: SdkBackend<'turn, 'host>,
    host_id: &'turn HostId,
}

impl<'turn, 'host> ProjectStore<'turn, 'host> {
    /// Pass the trusted host identity from startup's plugin IDs.
    pub fn new(host: &'turn mut Host<'host>, host_id: &'turn HostId) -> Self {
        Self {
            backend: SdkBackend {
                host: RefCell::new(host),
                last_entry_revision: Cell::new(None),
            },
            host_id,
        }
    }

    pub fn define(&self) -> Result<(), String> {
        self.backend.define_all(&store::shared_defs())
    }

    fn project_rows(&self) -> Result<DataRows, String> {
        let request = store::project_list_request().select(
            ["id", "rev"]
                .into_iter()
                .chain(projects::ROW_COLUMNS.iter().copied()),
        );
        store::fetch_all(&self.backend, request)
    }

    pub fn list(&self) -> Result<Registry, String> {
        Ok(projects::from_rows(&self.project_rows()?))
    }

    pub fn remember(
        &self,
        name: &str,
        root: Option<&str>,
        worktree_dir: Option<&str>,
    ) -> Result<Project, WriteError> {
        let (project, mutations) = projects::plan_remember(
            &self.project_rows().map_err(WriteError::Failed)?,
            name,
            root,
            worktree_dir,
        )
        .map_err(WriteError::Failed)?;
        if !mutations.is_empty() {
            self.backend.apply(mutations)?;
        }
        Ok(project)
    }

    pub fn forget(&self, name: &str) -> Result<Project, WriteError> {
        let name = name.trim();
        let rows = self.project_rows().map_err(WriteError::Failed)?;
        let project = projects::from_rows(&rows).remove(name).ok_or_else(|| {
            WriteError::Failed(format!("unknown project {name}; call project_list"))
        })?;
        self.backend.apply(vec![
            projects::assert_projects(&rows, "name", &[name]).map_err(WriteError::Failed)?,
            projects::delete_mutation(name),
        ])?;
        Ok(project)
    }

    /// Return the replaced name and its renamed project after the edit commits.
    pub fn rename(&self, name: &str, new_name: &str) -> Result<(String, Project), WriteError> {
        let change = projects::plan_rename(
            &self.project_rows().map_err(WriteError::Failed)?,
            name,
            new_name,
        )
        .map_err(WriteError::Failed)?;
        self.backend.apply(change.mutations)?;
        Ok((change.replaced, change.project))
    }

    /// Return the replaced name and the surviving project after the edit commits.
    pub fn merge(&self, source: &str, target: &str) -> Result<(String, Project), WriteError> {
        let change = projects::plan_merge(
            &self.project_rows().map_err(WriteError::Failed)?,
            source,
            target,
        )
        .map_err(WriteError::Failed)?;
        self.backend.apply(change.mutations)?;
        Ok((change.replaced, change.project))
    }
}

struct SdkBackend<'turn, 'host> {
    host: RefCell<&'turn mut Host<'host>>,
    last_entry_revision: Cell<Option<i64>>,
}

impl Backend for SdkBackend<'_, '_> {
    fn define(&self, def: &EntityDef) -> Result<DataSchemaInfo, String> {
        self.host
            .borrow_mut()
            .call(
                PluginCommand::DataDefineEntity {
                    namespace: Some(store::SHARED.into()),
                    def: def.clone(),
                    allow_destructive: false,
                },
                |reply| match reply {
                    TypedReply::DataSchema(schema) => Some(schema),
                    _ => None,
                },
            )
            .map_err(|error| format!("declaring entity: {error}"))
    }

    fn fetch(&self, request: &FetchRequest) -> Result<DataRows, String> {
        let rows = self
            .host
            .borrow_mut()
            .call(
                PluginCommand::DataFetch {
                    request: request.clone().in_namespace(store::SHARED),
                },
                |reply| match reply {
                    TypedReply::DataFetch(rows) => Some(rows),
                    _ => None,
                },
            )
            .map_err(|error| format!("fetching {}: {error}", request.entity))?;
        if !request.select.is_empty() && rows.columns != request.select {
            return Err(format!(
                "fetching {}: reply columns differ from the requested projection",
                request.entity
            ));
        }
        if request.entity == agent_proto::agents::rows::ENTRY_ENTITY {
            // Keep the raw boundary if the timeline decoder drops the entire window.
            self.last_entry_revision
                .set(
                    rows.rows
                        .last()
                        .and_then(|row| match rows.get(row, "revision") {
                            Some(DataValue::Int(revision)) => Some(*revision),
                            _ => None,
                        }),
                );
        }
        Ok(rows)
    }

    fn count(&self, request: &FetchRequest) -> Result<u64, String> {
        self.host
            .borrow_mut()
            .call(
                PluginCommand::DataCount {
                    request: request.clone().in_namespace(store::SHARED),
                },
                |reply| match reply {
                    TypedReply::Unsigned(count) => Some(count),
                    _ => None,
                },
            )
            .map_err(|error| format!("counting {}: {error}", request.entity))
    }

    fn apply(&self, mutations: Vec<Mutation>) -> Result<ApplyReport, WriteError> {
        self.host
            .borrow_mut()
            .call(
                PluginCommand::DataApply {
                    namespace: Some(store::SHARED.into()),
                    mutations,
                },
                |reply| match reply {
                    TypedReply::DataApply(report) => Some(report),
                    _ => None,
                },
            )
            .map_err(|error| {
                if let Error::Host(message) = &error
                    && let Some(conflict) = message.strip_prefix("data conflict: ")
                {
                    return WriteError::Conflict(conflict.into());
                }
                WriteError::Failed(format!("applying shared data: {error}"))
            })
    }

    fn watch(&self, _request: &FetchRequest, _mode: WatchMode) -> Result<DataWatchHandle, String> {
        Err("project-store does not support watches".into())
    }
}

#[cfg(test)]
#[path = "unit/project_store.rs"]
mod project_store_tests;
