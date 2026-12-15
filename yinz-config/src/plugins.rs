//! Plugins configuration metadata
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use yinz_runtime::consts::{BUILTIN_PLUGIN_NAMES, MAX_PLUGIN_SOURCE_BYTES};
use yinz_runtime::errors::prelude::*;
use {
    yinz_types::input::layout::PluginUserConfiguration, yinz_types::input::layout::RunPlugin,
    yinz_types::input::layout::RunPluginLocation,
};

use yinz_types::input::plugins::{native_key, plugin_entry, PluginEntry, MANIFEST_NAME};

#[derive(Clone, Debug, PartialEq, Eq, Hash, Deserialize, Serialize)]
pub struct ManifestSelection {
    pub selected: PathBuf,
    pub root: PathBuf,
    /// Set only after the manifest and its declarations have been validated.
    pub runner: Option<String>,
}

impl ManifestSelection {
    pub fn identity(&self) -> PathBuf {
        self.root.join(MANIFEST_NAME)
    }

    pub fn read(&mut self, repository: Option<&Path>) -> Result<()> {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        {
            self.read_file(repository).map(drop)
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        {
            self.runner = None;
            let _ = repository;
            bail!("manifest plugins are unsupported on this platform")
        }
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub fn read_file(
        &mut self,
        repository: Option<&Path>,
    ) -> Result<crate::plugin_manifest::ManifestFile> {
        self.runner = None;
        use crate::plugin_manifest::{read_manifest, ManifestLaunch};
        let file = read_manifest(&self.selected, repository)
            .with_context(|| format!("read manifest {}", self.selected.display()))?;
        if file.manifest_dir != self.root {
            bail!(
                "manifest directory changed during selection: {}",
                self.selected.display()
            );
        }
        self.runner = Some(match &file.manifest.launch {
            ManifestLaunch::Exec(_) => "exec".into(),
            ManifestLaunch::Configured { runner, .. } => runner.clone(),
        });
        Ok(file)
    }

    pub fn new(selected: PathBuf) -> Result<Self> {
        let parent = selected.parent().context("missing manifest parent")?;
        let parent = if parent.as_os_str().is_empty() {
            Path::new(".")
        } else {
            parent
        };
        let root = parent
            .canonicalize()
            .with_context(|| format!("resolve manifest directory {}", parent.display()))?;
        Ok(Self {
            selected,
            root,
            runner: None,
        })
    }
}

/// A directory won the search, but its manifest was absent. Keep the
/// candidate for focus lookups without treating it as a loadable manifest.
#[derive(Debug)]
pub struct MissingDirectoryManifest(pub PathBuf);

impl std::fmt::Display for MissingDirectoryManifest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "expected manifest {}", self.0.display())
    }
}

/// File lookup ended without selecting a manifest or encountering a manifest error.
/// Scheme-only commands may still have an independent managed destination.
#[derive(Debug, thiserror::Error)]
pub enum NonManifestFile {
    #[error("unsupported plugin file {}", path.display())]
    Unsupported { path: PathBuf, regular: bool },
    #[error("{0}")]
    Other(String),
}

pub enum FileSelection {
    Steel(Option<PathBuf>),
    Manifest(ManifestSelection),
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Deserialize, Serialize)]
pub struct PluginConfig {
    /// Path of the plugin, see resolve_source for lookup semantics
    pub path: PathBuf,
    /// Allow command execution from plugin
    pub _allow_exec_host_cmd: bool,
    /// Stable repository descriptor, builtin tag or selected file identity.
    pub location: RunPluginLocation,
    /// Custom configuration for this plugin
    pub initial_userspace_configuration: PluginUserConfiguration,
    /// plugin initial working directory
    pub initial_cwd: Option<PathBuf>,
    /// The path as the user wrote it, when this plugin was named by a relative `file:` URL.
    /// `path` above is absolute by then - the cwd was joined onto it at parse time - so this is
    /// what the folder lookups below have to join instead. See
    /// `yinz_runtime::plugin_location::parse_plugin_location_with_relative`.
    pub relative_path: Option<PathBuf>,
    #[serde(default)]
    pub repository_root: Option<PathBuf>,
    #[serde(default)]
    pub installed_commit: Option<String>,
    #[serde(default)]
    pub manifest: Option<ManifestSelection>,
}

/// Read one candidate script source. `Ok(None)` means only that nothing is there, so the search can
/// go on; anything else - a permission denied, a directory where a file was expected - is an
/// error the user needs to see rather than a reason to keep looking and then report the wrong
/// path as missing.
fn read_source_file(path: &Path) -> Result<Option<String>> {
    use std::io::Read;
    let read = || -> std::io::Result<String> {
        let mut options = fs::OpenOptions::new();
        options.read(true);
        // A FIFO must not block before we can validate the opened file.
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags(libc::O_NONBLOCK);
        }
        let file = options.open(path)?;
        if !file.metadata()?.is_file() {
            return Err(std::io::Error::other("plugin source is not a regular file"));
        }
        let mut source = String::new();
        file.take(MAX_PLUGIN_SOURCE_BYTES as u64 + 1)
            .read_to_string(&mut source)?;
        if source.len() > MAX_PLUGIN_SOURCE_BYTES {
            return Err(std::io::Error::other(
                "plugin exceeds 8 MiB source-file budget",
            ));
        }
        Ok(source)
    };
    match read() {
        Ok(source) => Ok(Some(source)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(anyhow!("{}", e))
            .with_context(|| format!("failed to read the plugin at '{}'", path.display())),
    }
}

impl PluginConfig {
    /// A "shared" plugin runs as a single instance for the whole session, rather than one
    /// instance per connected client. Opted into with a `shared true` key in the plugin's
    /// configuration block; builtin pane drivers always share their session lifetime.
    pub fn is_shared(&self) -> bool {
        // Pane drivers must survive detach and create only one pane per launch.
        if matches!(&self.location, RunPluginLocation::Yinz(tag) if matches!(tag.to_string().as_str(), "new-agent" | "agent-opencode" | "file-finder"))
        {
            return true;
        }
        match self
            .initial_userspace_configuration
            .inner()
            .get("shared")
            .map(|value| value.trim())
        {
            None => false,
            Some(value) => match value.parse::<bool>() {
                Ok(is_shared) => is_shared,
                Err(_) => {
                    log::warn!(
                        "Plugin {}: ignoring unparseable 'shared' configuration value: {:?}",
                        self.path.display(),
                        value
                    );
                    false
                },
            },
        }
    }
    pub fn from_run_plugin(run: &RunPlugin) -> Option<Self> {
        Self::resolve_in(run, []).ok()
    }

    pub fn resolve_in<'a>(
        run: &RunPlugin,
        directories: impl IntoIterator<Item = &'a Path>,
    ) -> Result<Self> {
        let mut config = Self::select_in(run, directories)?;
        if let Some(manifest) = &mut config.manifest {
            manifest.read(None)?;
        }
        Ok(config)
    }

    /// Select by metadata alone, before assigning ownership or consulting the runner registry.
    pub fn select_in<'a>(
        run: &RunPlugin,
        directories: impl IntoIterator<Item = &'a Path>,
    ) -> Result<Self> {
        let mut config = Self::declaration(run)?;
        if let RunPluginLocation::File(path) = &run.location {
            match config.candidate(directories)? {
                FileSelection::Manifest(manifest) => {
                    config.location = RunPluginLocation::File(manifest.identity());
                    config.manifest = Some(manifest);
                },
                FileSelection::Steel(_) => {
                    // Preserve the declared Steel identity until source publication.
                    if let Ok(canonical) = config.path.canonicalize() {
                        config.location = RunPluginLocation::File(canonical);
                    } else if config.path != *run.declared_path.as_ref().unwrap_or(path) {
                        config.location = RunPluginLocation::File(config.path.clone());
                    }
                },
            }
        }
        Ok(config)
    }

    fn declaration(run: &RunPlugin) -> Result<Self> {
        let path = match &run.location {
            RunPluginLocation::Git(source) => {
                yinz_runtime::plugin_location::validate_git_plugin(source)
                    .map_err(|e| anyhow!(e))?;
                source.entrypoint.clone()
            },
            RunPluginLocation::Yinz(tag) if BUILTIN_PLUGIN_NAMES.contains(&tag.as_str()) => {
                tag.as_str().into()
            },
            RunPluginLocation::Yinz(tag) => bail!("unknown builtin {tag}"),
            RunPluginLocation::File(path) => yinz_runtime::plugin_location::path_on_this_host(
                run.declared_path.as_ref().unwrap_or(path),
            ),
        };
        Ok(Self {
            path,
            location: run.location.clone(),
            relative_path: run.relative_path.clone(),
            initial_cwd: run.initial_cwd.clone(),
            _allow_exec_host_cmd: run._allow_exec_host_cmd,
            initial_userspace_configuration: run.configuration.clone(),
            repository_root: None,
            installed_commit: None,
            manifest: None,
        })
    }

    /// Metadata-only lookup for a fresh file identity. A selected manifest's
    /// final component must never be passed through source_path.
    pub fn select_file<'a>(
        run: &RunPlugin,
        directories: impl IntoIterator<Item = &'a Path>,
    ) -> Result<FileSelection> {
        Self::declaration(run)?.candidate(directories)
    }

    pub fn local_manifest(&self) -> Option<&ManifestSelection> {
        match self.location {
            RunPluginLocation::File(_) => self.manifest.as_ref(),
            _ => None,
        }
    }

    pub fn local_manifest_key(&self) -> Option<String> {
        self.local_manifest()
            .map(|m| native_key("yinz-manifest", &m.identity()))
    }

    /// A rootless overlay may refer to a directory available only on the loading host.
    pub fn overlay_identity(run: &RunPlugin) -> Result<Option<PathBuf>> {
        if let RunPluginLocation::File(path) = &run.location {
            let declared = run.declared_path.as_ref().unwrap_or(path);
            if run
                .relative_path
                .as_ref()
                .is_some_and(|p| p.is_relative() && !p.as_os_str().is_empty())
                && plugin_entry(declared) != PluginEntry::Lua
                && fs::symlink_metadata(declared)
                    .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
            {
                return Ok(None);
            }
        }
        Ok(Self::select_in(run, [])?.manifest.map(|m| m.identity()))
    }

    fn candidate<'a>(
        &self,
        directories: impl IntoIterator<Item = &'a Path>,
    ) -> Result<FileSelection> {
        let kind = plugin_entry(&self.path);
        if kind == PluginEntry::Lua {
            bail!(NonManifestFile::Other(
                "Lua plugins are no longer supported; migrate to Steel Scheme".into()
            ));
        }
        let mut tried = Vec::new();
        for path in std::iter::once(self.path.clone()).chain(self.fallback_paths(directories)) {
            let meta = match fs::symlink_metadata(&path) {
                Ok(meta) => meta,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    tried.push(format!("'{}'", path.display()));
                    continue;
                },
                Err(e) => {
                    let message = format!("failed to read the plugin at '{}'", path.display());
                    // This lookup precedes directory selection. Once a directory
                    // is selected below, errors belong to its manifest instead.
                    if kind != PluginEntry::Manifest {
                        return Err(e).context(NonManifestFile::Other(message));
                    }
                    return Err(e).context(message);
                },
            };
            // Never canonicalize or follow the final manifest name, even for a dangling link.
            let selected = if kind == PluginEntry::Manifest && !meta.is_dir() {
                path
            } else if meta.is_dir() || (meta.is_symlink() && path.is_dir()) {
                let selected = path.join(MANIFEST_NAME);
                if let Err(error) = fs::symlink_metadata(&selected) {
                    if error.kind() == std::io::ErrorKind::NotFound {
                        return Err(error).context(MissingDirectoryManifest(selected));
                    }
                    return Err(error)
                        .with_context(|| format!("expected manifest {}", selected.display()));
                }
                selected
            } else if kind == PluginEntry::Steel {
                // Steel has always followed the final link and searched again on ENOENT.
                if meta.is_symlink()
                    && fs::metadata(&path).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
                {
                    tried.push(format!("'{}'", path.display()));
                    continue;
                }
                return Ok(FileSelection::Steel(Some(path)));
            } else {
                bail!(NonManifestFile::Unsupported {
                    path,
                    regular: meta.is_file(),
                });
            };
            return ManifestSelection::new(selected).map(FileSelection::Manifest);
        }
        if kind == PluginEntry::Steel {
            // A missing Scheme source is still a valid declaration.
            return Ok(FileSelection::Steel(None));
        }
        let message = format!(
            "failed to find the plugin '{}'; looked in: {}",
            self.path.display(),
            tried.join(", ")
        );
        if kind == PluginEntry::Manifest {
            bail!(message);
        }
        bail!(NonManifestFile::Other(message))
    }

    /// Revisit the saved declaration when retrying. Keep the published identity
    /// until a replacement has actually loaded.
    pub fn reselect_manifest<'a>(
        &mut self,
        directories: impl IntoIterator<Item = &'a Path>,
    ) -> Result<()> {
        if matches!(self.location, RunPluginLocation::File(_)) {
            self.manifest = match self.candidate(directories)? {
                FileSelection::Manifest(manifest) => Some(manifest),
                FileSelection::Steel(_) => None,
            };
        }
        Ok(())
    }

    /// Read Scheme source, trying the declared path first and the user plugin directory only
    /// when a relative declaration is missing. Explicit absolute paths never fall back.
    /// Return the selected path so reload and diagnostics retain the same source identity.
    pub fn resolve_source(&self, user_plugin_dir: Option<&Path>) -> Result<(PathBuf, String)> {
        self.resolve_source_in(user_plugin_dir)
    }

    /// Candidate paths after the declared path, in the caller's search order.
    pub fn fallback_paths<'a>(
        &self,
        directories: impl IntoIterator<Item = &'a Path>,
    ) -> impl Iterator<Item = PathBuf> {
        let relative = self.relative_path.as_deref().unwrap_or(&self.path);
        directories
            .into_iter()
            .map(move |dir| dir.join(relative))
            .filter(|path| *path != self.path)
    }

    pub fn resolve_source_in<'a>(
        &self,
        directories: impl IntoIterator<Item = &'a Path>,
    ) -> Result<(PathBuf, String)> {
        if self.manifest.is_some() || plugin_entry(&self.path) == PluginEntry::Manifest {
            bail!("a plugin manifest is not Scheme source");
        }
        if matches!(self.location, RunPluginLocation::Git(_)) {
            let root = self
                .repository_root
                .as_ref()
                .context("repository plugin was not prepared")?;
            let path = self
                .path
                .canonicalize()
                .context("resolve repository entrypoint")?;
            if !path.starts_with(root) {
                bail!("plugin entrypoint escapes repository");
            }
            return Ok((
                path.clone(),
                read_source_file(&path)?.context("repository entrypoint missing")?,
            ));
        }
        if self.is_builtin() {
            return Err(anyhow!(
                "'{}' is an installed builtin; the plugin host resolves it in the selected data directory",
                self.path.display()
            ));
        }

        let directories: Vec<_> = directories.into_iter().collect();
        let FileSelection::Steel(path) = self.candidate(directories.iter().copied())? else {
            bail!("a plugin manifest is not Scheme source");
        };
        if let Some(path) = path
            && let Some(source) = read_source_file(&path)?
        {
            return Ok((path, source));
        }
        let tried = std::iter::once(self.path.clone())
            .chain(self.fallback_paths(directories))
            .map(|path| format!("'{}'", path.display()))
            .collect::<Vec<_>>()
            .join(", ");
        bail!(
            "failed to find the plugin '{}'; looked in: {}",
            self.path.display(),
            tried
        )
    }

    pub fn is_builtin(&self) -> bool {
        matches!(self.location, RunPluginLocation::Yinz(_))
    }
}

#[cfg(test)]
#[path = "unit/plugins_tests.rs"]
mod tests;

#[cfg(all(test, unix))]
#[path = "unit/plugin_sources.rs"]
mod source_tests;
