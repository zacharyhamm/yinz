//! Steel entry selection and discovery on an initialized parent.
use super::source_root;
use crate::{
    plugin_loader::{describe_pane, script_start_error},
    plugin_process::{PluginProcess, RunnerSpec},
    runner::{Entry, PreparedEntry, Runner},
    runner_registry::RunnerRegistry,
};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};
use yinz_config::plugins::PluginConfig;
use yinz_runtime::errors::prelude::*;
pub(crate) use yinz_steel::modules::SourceRoot;
use yinz_types::input::layout::RunPluginLocation;

pub(crate) fn read_entry(root: &SourceRoot) -> Result<String> {
    root.read_entry()
}

#[derive(Debug)]
pub(crate) struct Steel;

impl Runner for Steel {
    fn read_entry(
        &self,
        config: &PluginConfig,
        directories: [Option<&Path>; 2],
        data_dir: &Path,
    ) -> Result<Entry> {
        let ScriptSource {
            path,
            source,
            guard,
        } = script_source(config, directories.into_iter().flatten(), data_dir)?;
        Ok(Entry {
            path,
            source: Some(source),
            guard,
        })
    }

    fn prepare(&self, entry: Entry, scan: bool) -> Result<PreparedEntry> {
        let declaration = if scan {
            yinz_steel::manifest::readable_pane_declaration(
                entry
                    .source
                    .as_deref()
                    .context("missing Steel entry source")?,
            )
            .context("reading the plugin's pane declaration")?
        } else {
            None
        };
        Ok(PreparedEntry {
            path: entry.path,
            source: entry.source,
            guard: entry.guard,
            declaration,
            confirm_if_scanned: true,
        })
    }

    fn spec(&self, prepared: &PreparedEntry, registry: &RunnerRegistry) -> Result<RunnerSpec> {
        registry.steel(
            prepared
                .source
                .clone()
                .context("missing Steel entry source")?,
            &prepared.path,
        )
    }

    fn pane_declared(
        &self,
        process: &mut PluginProcess,
        configuration: &BTreeMap<String, String>,
    ) -> Result<bool> {
        process.pane_declared(configuration)
    }

    fn mismatch(&self, scanned: bool, evaluated: bool) -> String {
        pane_declaration_mismatch(scanned, evaluated)
    }

    fn worker_names(&self, _: &PreparedEntry, process: &mut PluginProcess) -> Result<Vec<String>> {
        process.worker_names()
    }
}

/// The load error for a module whose evaluated declaration differs from the scan of its source.
pub(crate) fn pane_declaration_mismatch(scanned: bool, evaluated: bool) -> String {
    format!(
        "(yinz-declare-pane) must appear literally at the top level of the entry file (found {}, \
         evaluated {})",
        describe_pane(scanned),
        describe_pane(evaluated)
    )
}

/// Keep the selected entry and its publication lock together through prefetch,
/// client cloning and each asynchronous named worker's first evaluation.
#[derive(Clone, Debug)]
pub(crate) struct ScriptSource {
    pub(crate) path: PathBuf,
    pub(crate) source: Arc<str>,
    pub(crate) guard: Option<Arc<fs::File>>,
}

impl ScriptSource {
    fn installed(path: PathBuf, guard: Option<Arc<fs::File>>) -> Result<Self> {
        let source = read_entry(&source_root(&path, None)?)?;
        Ok(Self {
            path,
            source: source.into(),
            guard,
        })
    }
}

#[cfg(test)]
thread_local! {
    pub(crate) static BEFORE_SOURCE_LOCK: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
}

pub(crate) fn script_source<'a>(
    plugin_config: &'a PluginConfig,
    directories: impl IntoIterator<Item = &'a Path>,
    _data_dir: &Path,
) -> Result<ScriptSource> {
    use yinz_runtime::builtin_generation::source_read_guard;
    let initial = match &plugin_config.location {
        RunPluginLocation::Yinz(tag) => {
            yinz_runtime::builtins::lookup(tag.as_str())
                .with_context(|| format!("unknown builtin plugin '{tag}'"))?;
            anyhow::bail!("builtin plugin '{tag}' has no Scheme source");
        },
        RunPluginLocation::File(path) => source_read_guard(path)?.map(Arc::new),
        _ => None,
    };
    resolve_script_source(plugin_config, directories, initial)
        .with_context(|| script_start_error(plugin_config))
}

fn resolve_script_source<'a>(
    plugin_config: &'a PluginConfig,
    directories: impl IntoIterator<Item = &'a Path>,
    direct_guard: Option<Arc<fs::File>>,
) -> Result<ScriptSource> {
    use yinz_runtime::builtin_generation::{source_path, source_read_guard};

    // A direct installed URL may only exist in the session's retained tree.
    if let RunPluginLocation::File(path) = &plugin_config.location {
        let retained = source_path(path)?;
        if &retained != path {
            return ScriptSource::installed(retained, direct_guard);
        }
    }

    let directories: Vec<_> = directories.into_iter().collect();
    #[cfg(test)]
    crate::plugin_process::preparation_observation::resolved(&plugin_config.path);
    let path = std::iter::once(plugin_config.path.clone())
        .chain(plugin_config.fallback_paths(directories.iter().copied()))
        .find(|path| path.exists())
        .context("missing test fixture")?;
    let source = read_entry(&source_root(&path, None)?)?;
    let canonical = path
        .canonicalize()
        .context("resolve selected plugin entrypoint")?;
    if let Some(guard) = direct_guard
        && path == canonical
        && matches!(&plugin_config.location, RunPluginLocation::File(declared) if declared == &path)
    {
        return Ok(ScriptSource {
            path,
            source: source.into(),
            guard: Some(guard),
        });
    }

    // A relative URL can land in a different installation, including via
    // a directory symlink. Discovery bytes cannot cross a publication.
    #[cfg(test)]
    BEFORE_SOURCE_LOCK.with(|hook| {
        if let Some(before) = hook.take() {
            before();
        }
    });
    // A symlinked user directory can spell plugins/builtins while pointing
    // at ordinary files. Only use that spelling for a retained generation.
    let lock = match source_read_guard(&canonical)? {
        None if path != canonical && source_path(&path)? != path => source_read_guard(&path)?,
        lock => lock,
    };
    let Some(lock) = lock else {
        return Ok(ScriptSource {
            path: canonical,
            source: source.into(),
            guard: None,
        });
    };
    drop(source);
    let guard = Some(Arc::new(lock));
    let recheck = || -> Result<()> {
        anyhow::ensure!(
            path.canonicalize()
                .context("recheck installed plugin entrypoint")?
                == canonical,
            "installed plugin selection changed during lookup"
        );
        Ok(())
    };
    recheck()?;
    let retained = source_path(&path)?;
    if retained != path {
        return ScriptSource::installed(retained, guard);
    }
    if path != canonical {
        let retained = source_path(&canonical)?;
        if retained != canonical {
            // The alias resolves to the installed file for permissions, reload and
            // diagnostics. Steel maps that path to this same snapshot for imports.
            return Ok(ScriptSource {
                path: canonical,
                ..ScriptSource::installed(retained, guard)?
            });
        }
    }
    #[cfg(test)]
    crate::plugin_process::preparation_observation::resolved(&plugin_config.path);
    let source = read_entry(&source_root(&path, None)?)?;
    recheck()?;
    Ok(ScriptSource {
        path: canonical,
        source: source.into(),
        guard,
    })
}

// Only unit tests can inject a reference guest. No selector, file contents or
// environment variable can opt a real plugin into this runner.
static FIXTURES: std::sync::Mutex<std::collections::BTreeMap<PathBuf, PathBuf>> =
    std::sync::Mutex::new(std::collections::BTreeMap::new());

pub(crate) fn fixture(path: &Path) -> RunPluginLocation {
    let key = path.with_extension("reference");
    FIXTURES
        .lock()
        .unwrap()
        .insert(key.clone(), path.to_owned());
    RunPluginLocation::File(key)
}

pub(crate) fn lookup_fixture(run: &yinz_types::input::layout::RunPlugin) -> Option<PluginConfig> {
    let RunPluginLocation::File(key) = &run.location else {
        return None;
    };
    let mut config = reference_config(FIXTURES.lock().unwrap().get(key)?.clone());
    config.initial_userspace_configuration = run.configuration.clone();
    Some(config)
}

pub(crate) fn reference_config(path: PathBuf) -> PluginConfig {
    PluginConfig {
        location: RunPluginLocation::File(path.clone()),
        path,
        initial_userspace_configuration: Default::default(),
        _allow_exec_host_cmd: false,
        initial_cwd: None,
        relative_path: None,
        repository_root: None,
        installed_commit: None,
        manifest: None,
    }
}
