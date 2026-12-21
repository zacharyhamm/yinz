//! Inputs shared by a load ticket and its initial clients. Each process still
//! consumes a fresh spec on its own thread.
use crate::plugin_process::{PluginProcess, RunnerSpec};
use crate::runner_registry::RunnerRegistry;
use std::{
    collections::BTreeMap,
    fmt::Debug,
    path::{Path, PathBuf},
};
use yinz_config::plugins::PluginConfig;
use yinz_runtime::errors::prelude::*;
use yinz_types::pane_declaration::PaneDeclaration;

#[derive(Clone, Debug)]
pub(crate) struct Entry {
    pub path: PathBuf,
}

#[derive(Clone, Debug)]
pub(crate) struct PreparedEntry {
    pub path: PathBuf,
    /// Unknown or unscanned is distinct from a known headless declaration.
    pub declaration: Option<PaneDeclaration>,
    /// Confirmation can also use an existing scan in the pane ledger.
    pub confirm_if_scanned: bool,
}

pub(crate) trait Runner: Debug + Send + Sync {
    fn build(&self) -> Option<&yinz_config::plugin_manifest::ManifestCommand> {
        None
    }
    fn grants(&self) -> Option<&[yinz_types::data::PermissionType]> {
        None
    }
    fn resolved_source_path(&self, path: &Path) -> Option<PathBuf> {
        Some(path.to_owned())
    }
    fn read_entry(
        &self,
        config: &PluginConfig,
        directories: [Option<&Path>; 2],
        data_dir: &Path,
    ) -> Result<Entry>;

    // An attaching client samples the ledger between selection and scanning.
    fn prepare(&self, entry: Entry, scan: bool) -> Result<PreparedEntry>;
    // Parents and named workers resolve against the same load-time snapshot.
    fn spec(&self, prepared: &PreparedEntry, registry: &RunnerRegistry) -> Result<RunnerSpec>;
    fn pane_declared(
        &self,
        process: &mut PluginProcess,
        configuration: &BTreeMap<String, String>,
    ) -> Result<bool>;
    fn mismatch(&self, scanned: bool, evaluated: bool) -> String;
    fn worker_names(
        &self,
        prepared: &PreparedEntry,
        process: &mut PluginProcess,
    ) -> Result<Vec<String>>;
}
