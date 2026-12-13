//! One immutable selection table per load, including any named workers.
use crate::plugin_process::{Recipe, RunnerSpec};
use std::{
    ffi::OsString,
    path::{Path, PathBuf},
    sync::Arc,
};
use yinz_config::config::PluginRunners;
use yinz_runtime::errors::prelude::*;
use yinz_steel::runner_client::Payload;

#[derive(Debug)]
pub(crate) struct RunnerRegistry(pub PluginRunners, pub fn() -> std::env::VarsOs);

impl Default for RunnerRegistry {
    fn default() -> Self {
        Self(Default::default(), std::env::vars_os)
    }
}

#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "ordinary launch inputs will be supplied by the manifest loader"
    )
)]
pub(crate) enum Input {
    Steel(Arc<str>),
    Exec {
        program: PathBuf,
        args: Vec<OsString>,
        root: PathBuf,
        runner: serde_json::Value,
    },
    Configured {
        entry: PathBuf,
        root: PathBuf,
        runner: serde_json::Value,
    },
}

impl RunnerRegistry {
    pub fn steel(&self, source: Arc<str>, path: &Path) -> Result<RunnerSpec> {
        self.resolve("steel", path, Input::Steel(source), &[])
    }
    pub fn resolve(
        &self,
        name: &str,
        path: &Path,
        input: Input,
        required: &'static [&'static str],
    ) -> Result<RunnerSpec> {
        let (program, args, env, payload) = match (name, input) {
            ("steel", Input::Steel(source)) => return Ok(crate::steel::spec(source, path)),
            ("steel", _) => bail!("runner steel requires Scheme source"),
            (
                "exec",
                Input::Exec {
                    program,
                    args,
                    root,
                    runner,
                },
            ) => {
                anyhow::ensure!(
                    !program.as_os_str().is_empty(),
                    "runner exec requires a program"
                );
                (
                    program,
                    args,
                    Default::default(),
                    Payload {
                        root,
                        entry: None,
                        runner,
                    },
                )
            },
            ("exec", _) => bail!("runner exec requires program and arguments"),
            (_, input) => {
                let command = self
                    .0
                    .get(name)
                    .with_context(|| format!("unknown plugin runner {name:?}"))?;
                let Input::Configured {
                    entry,
                    root,
                    runner,
                } = input
                else {
                    bail!("runner {name:?} requires an absolute entry")
                };
                anyhow::ensure!(
                    entry.is_absolute(),
                    "runner {name:?} requires an absolute entry"
                );
                let mut args: Vec<_> = command.args.iter().map(OsString::from).collect();
                args.push(entry.clone().into_os_string());
                (
                    PathBuf::from(&command.program),
                    args,
                    command.env.clone(),
                    Payload {
                        root,
                        entry: Some(entry),
                        runner,
                    },
                )
            },
        };
        anyhow::ensure!(
            payload.root.is_absolute(),
            "runner {name:?} requires an absolute root"
        );
        Ok(RunnerSpec {
            path: path.into(),
            label: name.into(),
            required,
            reserved_pipe: None,
            recipe: Recipe::Command {
                program,
                args,
                payload,
                env,
                server_environment: self.1,
            },
        })
    }
}
