//! Offline CLI selection, reporting and optional runner discovery.
use anyhow::{Context, Result};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{atomic::AtomicBool, Arc},
};
use yinz_builtins::{Builtin, PanePolicy};
use yinz_config::{
    config::Config,
    plugins::{ManifestSelection, NonManifestFile, PluginConfig},
};
use yinz_server::plugin_authoring::{git, manifest, resolve_explicit_plugin_path};
use yinz_types::{authoring::PluginCheckReport, input::layout::RunPluginLocation};

#[cfg(test)]
#[path = "unit/manifest_check.rs"]
mod tests;

pub(super) struct Targets<'a> {
    pub config: Option<&'a Config>,
    pub dir: Option<PathBuf>,
    pub bootstrap: Option<PathBuf>,
    pub data: &'a Path,
}

impl Targets<'_> {
    fn direct_file(&self, path: &Path) -> Result<PathBuf> {
        if !manifest::explicit(path) && path.extension().is_some_and(|ext| ext == "kdl") {
            // Only a regular file qualifies for filename advice. Keep lookup
            // failures outside the report, as for file: URL selection.
            let metadata = std::fs::metadata(path).with_context(|| {
                NonManifestFile::Other(format!("failed to read {}", path.display()))
            })?;
            if metadata.is_dir() {
                return yinz_config::plugins::directory_manifest(path);
            }
            if !metadata.is_file() {
                anyhow::bail!(NonManifestFile::Unsupported {
                    path: path.to_owned(),
                    regular: false,
                });
            }
            return Ok(path.to_owned());
        }
        manifest::file(path)
    }
}

struct Selected {
    selection: ManifestSelection,
    pin: Option<PathBuf>,
    location: RunPluginLocation,
    configuration: BTreeMap<String, String>,
}

impl Targets<'_> {
    fn select(&self, name: Option<&str>, file: Option<&Path>) -> Result<Option<Selected>> {
        let url;
        let mut run = None;
        let mut pin = None;
        let mut selected = None;
        let path = if let Some(path) = file {
            self.direct_file(path)?
        } else if let Some(name) = name {
            let alias = self
                .config
                .and_then(|config| config.plugins.aliases.get(name));
            run = if alias.is_none()
                && (name.starts_with("file:")
                    || yinz_runtime::plugin_location::is_git_descriptor(name))
            {
                url = yinz_runtime::plugin_location::run_plugin_from_url_with_cwd(
                    name,
                    Some(std::env::current_dir().context("resolve plugin working directory")?),
                )
                .context("resolve plugin URL")?;
                Some(&url)
            } else {
                alias
            };
            match run.map(|plugin| &plugin.location) {
                Some(RunPluginLocation::Git(source)) if manifest::explicit(&source.entrypoint) => {
                    let installed = git::select(self.data, source)?
                        .context("repository is not installed. Use plugins install")?;
                    pin = Some(installed.root);
                    installed.entrypoint
                },
                Some(RunPluginLocation::File(_)) => {
                    let run = run.context("missing file location")?;
                    match PluginConfig::select_file(
                        run,
                        [self.bootstrap.as_deref(), self.dir.as_deref()]
                            .into_iter()
                            .flatten(),
                    )
                    .with_context(|| format!("unsupported or missing source for {name:?}"))
                    {
                        Err(error) => {
                            // Only a resolved file URL can share the direct KDL
                            // diagnostic. Keep native lookup errors on stderr.
                            if alias.is_none()
                                && let Some(NonManifestFile::Unsupported {
                                    path,
                                    regular: true,
                                }) = error.downcast_ref()
                                && path.extension().is_some_and(|ext| ext == "kdl")
                            {
                                path.clone()
                            } else {
                                return Err(error);
                            }
                        },
                        Ok(selection) => {
                            let path = selection.selected.clone();
                            selected = Some(selection);
                            path
                        },
                    }
                },
                Some(_) => return Ok(None),
                None => {
                    if let Some(path) =
                        resolve_explicit_plugin_path(name, &std::env::current_dir()?)?
                    {
                        self.direct_file(&path)?
                    } else {
                        manifest::managed(
                            self.dir
                                .as_deref()
                                .context("no plugin folder is configured")?,
                            name,
                            false,
                        )?
                    }
                },
            }
        } else {
            return Ok(None);
        };
        if !manifest::explicit(&path) {
            if path.extension().is_some_and(|ext| ext == "kdl") {
                anyhow::bail!(
                    "{}: select a manifest named exactly plugin.kdl or its containing directory",
                    path.display()
                );
            }
            return Ok(None);
        }
        let selection = match selected {
            Some(selection) => selection,
            None => ManifestSelection::new(path)?,
        };
        Ok(Some(Selected {
            location: match run.map(|a| &a.location) {
                Some(location @ RunPluginLocation::Git(_)) => location.clone(),
                _ => RunPluginLocation::File(selection.identity()),
            },
            configuration: run
                .map(|a| a.configuration.inner().clone())
                .unwrap_or_default(),
            selection,
            pin,
        }))
    }

    pub fn check(
        &self,
        name: Option<&str>,
        file: Option<&Path>,
        json: bool,
        handshake: bool,
    ) -> Result<bool> {
        if file.is_none()
            && let Some(name) = name
        {
            if let Err(error) = yinz_runtime::plugin_location::validate_selector(name) {
                return print_report(&manifest::failure(error.to_string()), json, None, None)
                    .map(|_| true);
            }
            match super::builtin_target(name, self.config) {
                Ok(Some(tag)) => return self.check_builtin(&tag, json, handshake).map(|_| true),
                Err(error) => {
                    return print_report(
                        &manifest::failure(format!("{error:#}")),
                        json,
                        None,
                        None,
                    )
                    .map(|_| true);
                },
                Ok(None) => {},
            }
            if super::plugin_id_target(name)
                && !self
                    .config
                    .is_some_and(|config| config.plugins.aliases.contains_key(name))
            {
                return print_report(
                    &manifest::failure(format!("{name} is a session instance ID; use plugins status or check a builtin tag or source")),
                    json, None, None,
                ).map(|_| true);
            }
        }
        let target = match self.select(name, file) {
            Ok(Some(target)) => target,
            Ok(None) => {
                if handshake {
                    return print_report(
                        &manifest::failure("--handshake requires a plugin.kdl manifest"),
                        json,
                        None,
                        None,
                    )
                    .map(|_| true);
                }
                return Ok(false);
            },
            Err(error) if error.is::<NonManifestFile>() => return Err(error),
            Err(error) => {
                return print_report(&manifest::failure(format!("{error:#}")), json, None, None)
                    .map(|_| true)
            },
        };
        let runners = &self
            .config
            .context("missing plugin configuration")?
            .plugin_runners;
        let (mut report, launch) = manifest::check(
            &target.selection,
            target.pin.as_deref(),
            None,
            runners,
            std::env::var_os("PATH").as_deref(),
        );
        if handshake && report.diagnostics.is_empty() {
            let result = (|| -> Result<()> {
                let launch = launch.context("run the declared build before --handshake")?;
                let cancel = Arc::new(AtomicBool::new(false));
                let mut signals = Signals(Vec::new());
                for signal in [signal_hook::consts::SIGINT, signal_hook::consts::SIGTERM] {
                    signals
                        .0
                        .push(signal_hook::flag::register(signal, cancel.clone())?);
                }
                yinz_server::probe_manifest(
                    launch,
                    runners,
                    target.location,
                    &target.configuration,
                    cancel,
                    &mut report,
                )
            })();
            if let Err(error) = result {
                report.diagnostics.push(format!("handshake: {error:#}"))
            }
        }
        print_report(&report, json, Some(&target.selection.selected), None)?;
        Ok(true)
    }

    fn check_builtin(&self, tag: &str, json: bool, handshake: bool) -> Result<()> {
        let Some(builtin) = yinz_builtins::lookup(tag) else {
            return print_report(
                &manifest::failure(format!("unknown builtin plugin yinz:{tag}")),
                json,
                None,
                None,
            );
        };
        let mut report = PluginCheckReport {
            pane: Some(
                match builtin.pane {
                    PanePolicy::None => super::plugin_pane_column(Some(false)),
                    PanePolicy::Always => super::plugin_pane_column(Some(true)),
                    PanePolicy::Unless { .. } => "conditional",
                }
                .to_owned(),
            ),
            ..Default::default()
        };
        if handshake {
            report.diagnostics.push("--handshake requires a plugin.kdl manifest; SDK builtins support registration checks".into());
        } else if crate::builtin_sdk_runner::factory(tag.as_ref()).is_none() {
            report.diagnostics.push(format!(
                "no SDK runner factory is registered for yinz:{tag} in this executable"
            ));
        }
        print_report(&report, json, None, Some(builtin))
    }
}

struct Signals(Vec<signal_hook::SigId>);
impl Drop for Signals {
    fn drop(&mut self) {
        for signal in self.0.drain(..) {
            signal_hook::low_level::unregister(signal);
        }
    }
}

fn print_report(
    report: &PluginCheckReport,
    json: bool,
    path: Option<&Path>,
    builtin: Option<&Builtin>,
) -> Result<()> {
    if json {
        let mut report = serde_json::to_value(report).context("serialize plugin check")?;
        if let Some(builtin) = builtin {
            report["builtin"] = super::builtin_declaration(builtin);
        }
        println!("{report}");
    } else {
        if let Some(builtin) = builtin {
            let verdict = if report.diagnostics.is_empty() {
                " registration verified"
            } else {
                ""
            };
            println!("yinz:{} declared runner: sdk{verdict}", builtin.tag);
        }
        for entry in &report.outline {
            println!("{}: {}", entry.line, entry.text)
        }
        if let Some(pane) = &report.pane {
            println!("pane: {pane}")
        }
        for permission in &report.permissions {
            println!("permission: {permission}")
        }
        for warning in &report.warnings {
            eprintln!("warning: {warning}")
        }
    }
    if !report.diagnostics.is_empty() {
        if json {
            anyhow::bail!("plugin checks failed")
        }
        anyhow::bail!("{}", report.diagnostics.join("\n"))
    }
    if !json && let Some(path) = path {
        println!("{} checks successfully", path.display())
    }
    Ok(())
}
