//! Source-free preparation for the host's private SDK runner.
use crate::{
    manifest::describe_pane,
    plugin_process::{PluginProcess, Recipe, RunnerSpec},
    runner::{Entry, PreparedEntry, Runner},
    runner_registry::RunnerRegistry,
};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};
use yinz_config::plugins::PluginConfig;
use yinz_runtime::errors::prelude::*;
use yinz_types::pane_declaration::PaneDeclaration;

#[derive(Debug)]
pub(crate) struct Sdk {
    pub tag: &'static str,
    pub pane: PaneDeclaration,
}

impl Runner for Sdk {
    fn resolved_source_path(&self, _: &Path) -> Option<PathBuf> {
        None
    }

    fn read_entry(&self, _: &PluginConfig, _: [Option<&Path>; 2], _: &Path) -> Result<Entry> {
        Ok(Entry {
            path: self.tag.into(),
            #[cfg(test)]
            source: None,
            #[cfg(test)]
            guard: None,
        })
    }

    fn prepare(&self, entry: Entry, _: bool) -> Result<PreparedEntry> {
        Ok(PreparedEntry {
            path: entry.path,
            #[cfg(test)]
            source: None,
            guard: None,
            declaration: Some(self.pane.clone()),
            confirm_if_scanned: true,
        })
    }

    fn spec(&self, prepared: &PreparedEntry, registry: &RunnerRegistry) -> Result<RunnerSpec> {
        Ok(RunnerSpec {
            path: prepared.path.clone(),
            label: "builtin-sdk".into(),
            required: &[],
            recipe: Recipe::BuiltinSdk {
                tag: self.tag,
                server_environment: registry.1,
            },
        })
    }

    fn pane_declared(
        &self,
        process: &mut PluginProcess,
        configuration: &BTreeMap<String, String>,
    ) -> Result<bool> {
        describe_pane(process, configuration, self.pane.applies(configuration))
    }

    fn mismatch(&self, scanned: bool, evaluated: bool) -> String {
        format!(
            "builtin SDK pane declaration ({scanned}) disagrees with runner Describe ({evaluated})"
        )
    }

    fn worker_names(&self, _: &PreparedEntry, _: &mut PluginProcess) -> Result<Vec<String>> {
        Ok(Vec::new())
    }
}

pub(crate) fn pane_declaration(policy: yinz_runtime::builtins::PanePolicy) -> PaneDeclaration {
    use yinz_runtime::builtins::PanePolicy;
    match policy {
        PanePolicy::None => PaneDeclaration::None,
        PanePolicy::Always => PaneDeclaration::Always,
        PanePolicy::Unless { key, value } => PaneDeclaration::Unless {
            key: key.into(),
            value: value.into(),
        },
    }
}
