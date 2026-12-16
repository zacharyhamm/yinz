//! Offline CLI selection, reporting and optional runner discovery.
use anyhow::{Context, Result};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{atomic::AtomicBool, Arc},
};
use yinz_builtins::{Builtin, Destination, PanePolicy};
use yinz_config::{
    config::Config,
    plugins::{FileSelection, ManifestSelection, NonManifestFile, PluginConfig},
};
use yinz_server::plugin_authoring::{
    authoring::is_script_plugin, git, manifest, resolve_explicit_plugin_path,
};
use yinz_types::{authoring::PluginCheckReport, input::layout::RunPluginLocation};

pub(super) struct Targets<'a> {
    pub config: Option<&'a Config>,
    pub dir: Option<PathBuf>,
    pub bootstrap: Option<PathBuf>,
    pub data: &'a Path,
}

#[derive(Clone, Copy)]
enum SelectionMode {
    Check,
    UnitTest,
    Mutation,
}

impl SelectionMode {
    fn direct_file(self, path: &Path) -> Result<PathBuf> {
        if matches!(self, Self::Check)
            && !manifest::explicit(path)
            && path.extension().is_some_and(|ext| ext == "kdl")
        {
            // Only a regular file qualifies for filename advice. Keep lookup
            // failures outside the report, as for file: URL selection.
            let metadata = std::fs::metadata(path).with_context(|| {
                NonManifestFile::Other(format!("failed to read {}", path.display()))
            })?;
            if metadata.is_dir() {
                return Ok(path.join(yinz_types::input::plugins::MANIFEST_NAME));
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
    fn select(
        &self,
        name: Option<&str>,
        file: Option<&Path>,
        mode: SelectionMode,
    ) -> Result<Option<Selected>> {
        let mut alias = None;
        let mut pin = None;
        let mut selected = None;
        let path = if let Some(path) = file {
            mode.direct_file(path)?
        } else if let Some(name) = name {
            alias = self
                .config
                .and_then(|config| config.plugins.aliases.get(name));
            let url;
            let run = if alias.is_none() && name.starts_with("file:") {
                url = yinz_runtime::plugin_location::run_plugin_from_url_with_cwd(
                    name,
                    Some(std::env::current_dir().context("resolve plugin working directory")?),
                )
                .context("resolve plugin URL")?;
                // Direct Scheme URLs use the resolved filename, even for an
                // extensionless link. The URL parser preserves a plugin.kdl leaf.
                if let RunPluginLocation::File(path) = &url.location
                    && is_script_plugin(path)
                    && path.is_file()
                {
                    return Ok(None);
                }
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
                            if matches!(mode, SelectionMode::Check)
                                && alias.is_none()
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
                        Ok(FileSelection::Steel(_)) => return Ok(None),
                        Ok(FileSelection::Manifest(selection)) => {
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
                        mode.direct_file(&path)?
                    } else if matches!(mode, SelectionMode::Check)
                        && is_script_plugin(Path::new(name.trim()))
                    {
                        // Explicit managed Scheme names never probe for a manifest.
                        // Leave name validation and diagnostics to the Scheme command.
                        return Ok(None);
                    } else {
                        manifest::managed(
                            self.dir
                                .as_deref()
                                .context("no plugin folder is configured")?,
                            name,
                            matches!(mode, SelectionMode::Mutation),
                        )?
                    }
                },
            }
        } else {
            return Ok(None);
        };
        if !manifest::explicit(&path) {
            if matches!(mode, SelectionMode::Check)
                && path.extension().is_some_and(|ext| ext == "kdl")
            {
                anyhow::bail!(
                    "{}: select a manifest named exactly plugin.kdl or its containing directory, or a Scheme file (.scm, .ss or .sld)",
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
            location: match alias.map(|a| &a.location) {
                Some(location @ RunPluginLocation::Git(_)) => location.clone(),
                _ => RunPluginLocation::File(selection.identity()),
            },
            configuration: alias
                .map(|a| a.configuration.inner().clone())
                .unwrap_or_default(),
            selection,
            pin,
        }))
    }

    pub fn guard(&self, name: &str, operation: &str) -> Result<()> {
        self.guard_sdk_source(name, operation)?;
        // Unit tests check the selected leaf in testing::run and allow linked parents.
        let mode = if operation == "test" {
            SelectionMode::UnitTest
        } else {
            SelectionMode::Mutation
        };
        let alias = self
            .config
            .is_some_and(|config| config.plugins.aliases.contains_key(name));
        match self.select(Some(name), None, mode) {
            Ok(Some(target)) => {
                return manifest::require_scheme(
                    &target.selection.selected,
                    target.pin.as_deref().map(|root| (root, name)),
                    operation,
                )
            },
            // A former alias parent replaced by a file is stale. Other I/O
            // failures (including denied traversal) still block mutations.
            Err(error)
                if alias
                    && error.is::<NonManifestFile>()
                    && error
                        .downcast_ref::<std::io::Error>()
                        .is_none_or(|e| e.kind() == std::io::ErrorKind::NotADirectory) => {},
            Err(error) => return Err(error),
            Ok(None) => {},
        }
        if alias && let Some(dir) = self.dir.as_deref() {
            // A Scheme or builtin alias does not redirect a managed mutation.
            let destination =
                manifest::managed(dir, name, matches!(mode, SelectionMode::Mutation))?;
            manifest::require_scheme(&destination, None, operation)?;
        }
        Ok(())
    }

    pub fn guard_sdk_source(&self, name: &str, operation: &str) -> Result<()> {
        if let Some(tag) = super::builtin_target(name, self.config)?
            && yinz_builtins::lookup(&tag)
                .is_some_and(|builtin| matches!(builtin.destination, Destination::Sdk))
        {
            anyhow::bail!("cannot {operation} yinz:{tag}: SDK builtin has no Scheme source");
        }
        Ok(())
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
        let target = match self.select(name, file, SelectionMode::Check) {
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
        let mut report = PluginCheckReport::default();
        match builtin.destination {
            Destination::Sdk => {
                report.pane = Some(
                    match builtin.pane {
                        PanePolicy::None => super::plugin_pane_column(Some(false)),
                        PanePolicy::Always => super::plugin_pane_column(Some(true)),
                        PanePolicy::Unless { .. } => "conditional",
                    }
                    .to_owned(),
                );
                if handshake {
                    report.diagnostics.push("--handshake requires a plugin.kdl manifest; SDK builtins support registration checks".into());
                } else if crate::builtin_sdk_runner::factory(tag.as_ref()).is_none() {
                    report.diagnostics.push(format!(
                        "no SDK runner factory is registered for yinz:{tag} in this executable"
                    ));
                }
            },
            Destination::Steel => {
                let detail = match yinz_steel_builtins::builtin_path(self.data, tag) {
                    Ok(path) => format!(
                        "check the installed source with --file {:?} or its file: URL",
                        path
                    ),
                    Err(error) => format!("{error:#}"),
                };
                report.diagnostics.push(format!(
                    "source checks are unsupported for Steel builtin yinz:{tag}; {detail}"
                ));
            },
            Destination::Repl => {
                report
                    .diagnostics
                    .push(format!("yinz:{tag} is a REPL builtin with no source check"));
            },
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
        if let Some(builtin) = builtin
            && matches!(builtin.destination, Destination::Sdk)
        {
            let verdict = if report.diagnostics.is_empty() {
                " registration verified"
            } else {
                ""
            };
            println!(
                "yinz:{} declared runner: {}{verdict}",
                builtin.tag,
                super::builtin_runner_kind(builtin)
            );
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
