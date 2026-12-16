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

const MANIFEST_REASON: &str = "\nReason: ";

/// Extract only the runner diagnostic, leaving the full source in logs and status.
pub(crate) fn manifest_reason(error: &str) -> Option<String> {
    let attributed = error.strip_prefix("[plugin-source:")?;
    let (_, reason) = attributed.rsplit_once(MANIFEST_REASON)?;
    // The configured runner list and any debug backtrace follow the reason line.
    let reason = reason.lines().next()?;
    // Both runner diagnostics include one debug-quoted name. Even at two cells per
    // character, keep it within two 46-cell rows so the log command still fits.
    if let Some((prefix, rest)) = reason.split_once('"')
        && let Some((name, suffix)) = rest.rsplit_once('"')
        && let Some((end, _)) = name.char_indices().nth(40)
    {
        return Some(format!("{prefix}\"{}…\"{suffix}", &name[..end]));
    }
    Some(reason.to_owned())
}

#[derive(Debug)]
pub(crate) struct RunnerRegistry(pub PluginRunners, pub fn() -> std::env::VarsOs);

// Queued loads keep their original Arc. A TestPlugin request takes a fresh snapshot.
pub(crate) type CurrentRegistry = Arc<std::sync::Mutex<Arc<RunnerRegistry>>>;

impl Default for RunnerRegistry {
    fn default() -> Self {
        Self(Default::default(), std::env::vars_os)
    }
}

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
    /// Select a builtin before discovering manifests or reading Scheme source.
    pub(crate) fn select(
        &self,
        config: &mut yinz_config::plugins::PluginConfig,
        attempt: Option<&std::sync::OnceLock<String>>,
    ) -> Result<Option<Arc<dyn crate::runner::Runner>>> {
        use yinz_runtime::builtins::{lookup, Destination};
        use yinz_types::input::layout::RunPluginLocation;
        if let RunPluginLocation::Yinz(tag) = &config.location {
            let builtin = lookup(tag.as_str()).with_context(|| format!("unknown builtin {tag}"))?;
            return Ok(match builtin.destination {
                Destination::Sdk => Some(Arc::new(crate::builtin_sdk::Sdk {
                    tag: builtin.tag,
                    pane: crate::builtin_sdk::pane_declaration(builtin.pane),
                })),
                Destination::Steel | Destination::Repl => None,
            });
        }
        self.manifest(config, attempt)
    }

    fn manifest(
        &self,
        config: &mut yinz_config::plugins::PluginConfig,
        attempt: Option<&std::sync::OnceLock<String>>,
    ) -> Result<Option<Arc<dyn crate::runner::Runner>>> {
        use yinz_types::input::layout::RunPluginLocation;
        use yinz_types::input::plugins::{plugin_entry, PluginEntry};
        if config.manifest.is_none() && plugin_entry(&config.path) == PluginEntry::Manifest {
            if matches!(config.location, RunPluginLocation::Git(_))
                && config.repository_root.is_none()
            {
                bail!("repository plugin was not prepared");
            }
            config.manifest = Some(yinz_config::plugins::ManifestSelection::new(
                config.path.clone(),
            )?);
        }
        let Some(selection) = &mut config.manifest else {
            return Ok(None);
        };
        let path = selection.identity();
        let marker = yinz_plugin_authoring::LogIdentity::manifest(&config.location, &path).marker();
        if let Some(attempt) = attempt {
            let _ = attempt.set(marker.clone());
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        bail!("{marker} manifest plugins are unsupported on this platform");
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        {
            let file = selection
                .read_file(config.repository_root.as_deref())
                .context(marker.clone())?;
            crate::testing::check_manifest_permissions(
                &file.manifest.permissions,
                crate::testing::server_ceiling(),
            )
            .context(marker.clone())?;
            let name = selection
                .runner
                .as_deref()
                .context("missing manifest runner")?;
            let reason = if name != "exec" && !self.0.contains_key(name) {
                let configured = if self.0.is_empty() {
                    "(none)".to_owned()
                } else {
                    // A quoted KDL name can contain a newline followed by another Reason line.
                    self.0
                        .keys()
                        .map(|name| {
                            if name.contains(char::is_control) {
                                format!("{name:?}")
                            } else {
                                name.clone()
                            }
                        })
                        .collect::<Vec<_>>()
                        .join(", ")
                };
                format!("unknown plugin runner {name:?}\nconfigured runners: {configured}")
            } else {
                // A reload can reselect a different physical parent. Keep the declaration
                // for the next read, but initialize this instance with the prepared identity.
                if matches!(config.location, RunPluginLocation::File(_)) {
                    config.location = RunPluginLocation::File(path);
                }
                return Ok(Some(Arc::new(crate::manifest::Manifest {
                    file,
                    name: name.to_owned(),
                })));
            };
            // Keep the source prefix for log attribution and the short reason on its own line.
            bail!("{marker} {}{MANIFEST_REASON}{reason}", path.display());
        }
    }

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
