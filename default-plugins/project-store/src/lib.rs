//! The `yinz:project-store` service: typed project registry and agent archive operations for a
//! single SDK turn, and the headless plugin that answers the CLI with them.

#![forbid(unsafe_code)]

mod archive;
mod import;
mod plugin;

pub use agent_proto::run_history::{EntryPage, Filter, Found};
pub use archive::{Predecessors, RunDetail, RunListing, Timeline};
pub use import::Import;
pub use plugin::ProjectStorePlugin;
pub use project_data::projects::{Project, Registry};
pub use yinz_plugin_sdk::types::plugin_data::WriteError;

use project_data::{
    projects::{self, Repository},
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
            backend: SdkBackend::new(host),
            host_id,
        }
    }

    pub fn define(&self) -> Result<(), String> {
        self.backend.define_all(&store::shared_defs())
    }

    /// Every project row, with the identity and revision that guard an edit of it.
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

    /// Watch the registry's first page. A result with more rows than that is marked truncated.
    pub fn watch(&self) -> Result<DataWatchHandle, String> {
        self.backend
            .watch(&store::project_list_request(), WatchMode::Rows)
    }

    /// Make projects for these checkouts. A conflict, or a registry that could not be read,
    /// writes nothing: call again to decide from fresh rows.
    pub fn discover(&self, repositories: &[Repository]) -> Result<Discovered, WriteError> {
        let rows = self.project_rows().map_err(WriteError::Failed)?;
        let (registry, mutations) =
            projects::plan_discovery(&rows, repositories).map_err(WriteError::Failed)?;
        let unsaved = match mutations.is_empty() {
            true => None,
            false => match self.backend.apply(mutations) {
                Ok(_) => None,
                Err(WriteError::Failed(reason)) => Some(reason),
                Err(conflict) => return Err(conflict),
            },
        };
        Ok(Discovered { registry, unsaved })
    }

    pub fn remember(
        &self,
        name: &str,
        root: Option<&str>,
        worktree_dir: Option<&str>,
    ) -> Result<Remembered, WriteError> {
        let rows = self.project_rows().map_err(WriteError::Failed)?;
        self.remember_in(&rows, name, root, worktree_dir)
    }

    fn remember_in(
        &self,
        rows: &DataRows,
        name: &str,
        root: Option<&str>,
        worktree_dir: Option<&str>,
    ) -> Result<Remembered, WriteError> {
        let (project, mutations) =
            projects::plan_remember(rows, name, root, worktree_dir).map_err(WriteError::Failed)?;
        if !mutations.is_empty() {
            self.backend.apply(mutations)?;
        }
        let replaced = projects::from_rows(rows)
            .into_values()
            .find(|old| old.discovered && old.name != project.name && old.root == project.root)
            .map(|old| old.name);
        Ok(Remembered { project, replaced })
    }

    pub fn forget(&self, name: &str) -> Result<Project, WriteError> {
        let rows = self.project_rows().map_err(WriteError::Failed)?;
        self.forget_in(&rows, name)
    }

    fn forget_in(&self, rows: &DataRows, name: &str) -> Result<Project, WriteError> {
        let name = name.trim();
        let project = projects::from_rows(rows).remove(name).ok_or_else(|| {
            WriteError::Failed(format!("unknown project {name}; call project_list"))
        })?;
        self.backend.apply(vec![
            projects::assert_projects(rows, "name", &[name]).map_err(WriteError::Failed)?,
            projects::delete_mutation(name),
        ])?;
        Ok(project)
    }

    /// Return the replaced name and its renamed project after the edit commits.
    pub fn rename(&self, name: &str, new_name: &str) -> Result<(String, Project), WriteError> {
        let rows = self.project_rows().map_err(WriteError::Failed)?;
        self.commit(projects::plan_rename(&rows, name, new_name))
    }

    /// Return the replaced name and the surviving project after the edit commits.
    pub fn merge(&self, source: &str, target: &str) -> Result<(String, Project), WriteError> {
        let rows = self.project_rows().map_err(WriteError::Failed)?;
        self.commit(projects::plan_merge(&rows, source, target))
    }

    fn commit(
        &self,
        change: Result<projects::Change, String>,
    ) -> Result<(String, Project), WriteError> {
        let change = change.map_err(WriteError::Failed)?;
        self.backend.apply(change.mutations)?;
        Ok((change.replaced, change.project))
    }
}

/// The registry after a discovery pass.
#[derive(Debug)]
pub struct Discovered {
    pub registry: Registry,
    /// Why the store refused the changes, when it was not because another writer came first.
    /// The registry then holds projects that no row records.
    pub unsaved: Option<String>,
}

#[derive(Debug)]
pub struct Remembered {
    pub project: Project,
    /// The discovered project that had this root under another name.
    pub replaced: Option<String>,
}

pub struct SdkBackend<'turn, 'host> {
    host: RefCell<&'turn mut Host<'host>>,
    last_entry_revision: Cell<Option<i64>>,
}

impl<'turn, 'host> SdkBackend<'turn, 'host> {
    pub fn new(host: &'turn mut Host<'host>) -> Self {
        Self {
            host: RefCell::new(host),
            last_entry_revision: Cell::new(None),
        }
    }
    pub fn command(&self, command: PluginCommand) -> Result<TypedReply, Error> {
        self.host.borrow_mut().command(command)
    }
    pub fn log(&self, message: &str) {
        self.host.borrow_mut().log(message);
    }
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
            .map_err(user_text)?;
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
            .map_err(user_text)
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
                    && let Some(conflict) = message.strip_prefix(CONFLICT_PREFIX)
                {
                    return WriteError::Conflict(conflict.into());
                }
                WriteError::Failed(user_text(error))
            })
    }

    fn watch(&self, request: &FetchRequest, mode: WatchMode) -> Result<DataWatchHandle, String> {
        self.host
            .borrow_mut()
            .call(
                PluginCommand::DataWatch {
                    request: request.clone().in_namespace(store::SHARED),
                    mode,
                },
                |reply| match reply {
                    TypedReply::DataWatch(handle) => Some(handle),
                    _ => None,
                },
            )
            .map_err(user_text)
    }
}

/// How the host starts a refusal of a guarded write.
const CONFLICT_PREFIX: &str = "data conflict: ";

/// CLI callers read these errors, so a host error keeps only the host's own words.
fn user_text(error: Error) -> String {
    error.into_user().to_string()
}

#[cfg(test)]
#[path = "unit/project_store.rs"]
mod project_store_tests;
