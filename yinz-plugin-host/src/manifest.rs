//! The immutable manifest belongs to the ticket, including its initial peers.
use crate::{
    plugin_process::{PluginProcess, RunnerSpec},
    runner::{Entry, PreparedEntry, Runner},
    runner_registry::{Input, RunnerRegistry},
};
use std::{collections::BTreeMap, path::Path};
use yinz_config::{
    plugin_manifest::{ManifestFile, ManifestLaunch, ManifestProgram, PaneDeclaration as Pane},
    plugins::PluginConfig,
};
use yinz_runtime::errors::prelude::*;
use yinz_types::{data::PermissionType, pane_declaration::PaneDeclaration};

#[derive(Debug)]
pub(crate) struct Manifest {
    pub file: ManifestFile,
    pub name: String,
}

impl Runner for Manifest {
    fn build(&self) -> Option<&yinz_config::plugin_manifest::ManifestCommand> {
        self.file.manifest.build.as_ref()
    }

    fn grants(&self) -> Option<&[PermissionType]> {
        Some(&self.file.manifest.permissions)
    }

    fn read_entry(&self, _: &PluginConfig, _: [Option<&Path>; 2], _: &Path) -> Result<Entry> {
        Ok(Entry {
            path: self.file.selected.clone(),
            #[cfg(test)]
            source: None,
            #[cfg(test)]
            guard: None,
        })
    }

    fn prepare(&self, entry: Entry, _: bool) -> Result<PreparedEntry> {
        let declaration = match &self.file.manifest.pane {
            Pane::None => PaneDeclaration::None,
            Pane::Always => PaneDeclaration::Always,
            Pane::Unless { key, value } => PaneDeclaration::Unless {
                key: key.clone(),
                value: value.clone(),
            },
        };
        Ok(PreparedEntry {
            path: entry.path,
            #[cfg(test)]
            source: None,
            guard: None,
            declaration: Some(declaration),
            confirm_if_scanned: true,
        })
    }

    fn spec(&self, prepared: &PreparedEntry, registry: &RunnerRegistry) -> Result<RunnerSpec> {
        self.file
            .validate_launch()
            .context("validating manifest launch")?;
        let root = self.file.manifest_dir.clone();
        let runner = serde_json::Value::Null;
        let input = match &self.file.manifest.launch {
            ManifestLaunch::Exec(command) => Input::Exec {
                program: match &command.program {
                    ManifestProgram::Lookup(program) | ManifestProgram::RelativePath(program) => {
                        program.into()
                    },
                },
                args: command.args.iter().map(Into::into).collect(),
                root,
                runner,
            },
            ManifestLaunch::Configured { entrypoint, .. } => Input::Configured {
                entry: root.join(entrypoint),
                root,
                runner,
            },
        };
        registry.resolve(&self.name, &prepared.path, input, &[])
    }

    fn pane_declared(
        &self,
        process: &mut PluginProcess,
        configuration: &BTreeMap<String, String>,
    ) -> Result<bool> {
        describe_pane(
            process,
            configuration,
            self.file.manifest.pane.applies(configuration),
        )
    }

    fn mismatch(&self, scanned: bool, evaluated: bool) -> String {
        format!(
            "manifest pane declaration ({scanned}) disagrees with runner Describe ({evaluated})"
        )
    }
    fn worker_names(&self, _: &PreparedEntry, process: &mut PluginProcess) -> Result<Vec<String>> {
        let names = &self.file.manifest.workers;
        if process
            .env()
            .runner
            .as_ref()
            .is_some_and(|ready| ready.supports("describe-names"))
        {
            process
                .with_runtime(false, |callback| {
                    let outcome = callback.worker.describe_names()?;
                    let reported = callback.collect(outcome)?;
                    anyhow::ensure!(
                        reported.len() == names.len()
                            && reported.iter().all(|name| names.contains(name)),
                        "manifest worker roster disagrees with runner DescribeNames"
                    );
                    Ok(())
                })
                .with_context(|| {
                    format!(
                        "plugin {} runner {:?} worker discovery",
                        process.env().plugin_id,
                        self.name
                    )
                })?;
        }
        Ok(names.clone())
    }
}

// Public v1 Describe is optional when the host already has a pane declaration.
pub(crate) fn describe_pane(
    process: &mut PluginProcess,
    configuration: &BTreeMap<String, String>,
    declared: bool,
) -> Result<bool> {
    if !process
        .env()
        .runner
        .as_ref()
        .is_some_and(|ready| ready.supports("describe"))
    {
        return Ok(declared);
    }
    process.with_runtime(false, |callback| {
        let outcome = callback.worker.describe(
            serde_json::to_value(configuration).context("encoding plugin configuration")?,
        )?;
        callback.collect(outcome)
    })
}
