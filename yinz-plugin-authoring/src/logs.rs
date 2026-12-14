//! Source-aware log selection, shared by the CLI and plugin host.
use std::path::{Path, PathBuf};
use yinz_config::plugins::{FileSelection, PluginConfig};
use yinz_runtime::errors::prelude::*;
use yinz_types::input::{
    layout::{RunPlugin, RunPluginLocation},
    plugins::{plugin_entry, PluginAliases, PluginEntry},
};

#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct LogIdentity {
    path: Option<String>,
    repository: Option<String>,
    builtin: Option<String>,
}

use yinz_runtime::common_path::source_path;

// Preserve non-UTF-8 filesystem names as well as control characters without lossy collisions.
fn path_identity(path: &Path) -> String {
    path.as_os_str()
        .as_encoded_bytes()
        .escape_ascii()
        .to_string()
}

impl LogIdentity {
    pub fn new(location: &RunPluginLocation, path: &Path, cwd: &Path) -> Self {
        match location {
            RunPluginLocation::Yinz(tag) => Self {
                builtin: Some(tag.to_string()),
                ..Self::default()
            },
            RunPluginLocation::File(_) => Self {
                path: Some(path_identity(&source_path(path, cwd))),
                ..Self::default()
            },
            RunPluginLocation::Git(repository) => Self {
                path: Some(path_identity(&source_path(path, cwd))),
                ..Self::repository(repository)
            },
        }
    }

    /// Already selected physical parent with the original final component.
    pub fn manifest(location: &RunPluginLocation, path: &Path) -> Self {
        let mut identity = match location {
            RunPluginLocation::Git(repo) => Self::repository(repo),
            _ => Self::default(),
        };
        identity.path = Some(path_identity(path));
        identity
    }

    /// Repository failures before installation have no resolved source file.
    pub fn repository(repository: &yinz_types::input::git_plugin::GitPlugin) -> Self {
        Self {
            repository: Some(repository.descriptor()),
            ..Self::default()
        }
    }

    pub fn marker(&self) -> String {
        format!(
            "[plugin-source:{}]",
            serde_json::to_string(self).expect("log identity is serializable")
        )
    }
}

#[derive(Debug)]
pub enum LogTarget {
    File(PathBuf),
    Repository(String),
    Builtin(String),
    Legacy(PathBuf),
}

/// Resolve explicit filesystem targets without canonicalizing or requiring a source file.
/// Bare names remain the caller's managed-plugin lookup.
pub fn resolve_explicit_plugin_path(target: &str, cwd: &Path) -> Result<Option<PathBuf>> {
    if target.starts_with("file:") {
        let location =
            yinz_runtime::plugin_location::parse_plugin_location(target, Some(cwd.to_owned()))
                .context("resolve plugin URL")?;
        if let RunPluginLocation::File(path) = location {
            return Ok(Some(path));
        }
    }
    if Path::new(target).is_absolute() || target.starts_with("./") || target.starts_with("../") {
        return Ok(Some(cwd.join(target)));
    }
    Ok(None)
}

pub fn resolve_log_target(
    name: &str,
    dir: Option<&Path>,
    site: Option<&Path>,
    aliases: &PluginAliases,
    cwd: &Path,
) -> Result<LogTarget> {
    let roots = [dir, site].into_iter().flatten();
    if let Some(plugin) = aliases.aliases.get(name) {
        return Ok(match &plugin.location {
            RunPluginLocation::File(path) => {
                let config = PluginConfig::select_in(plugin, roots.clone())
                    .context("resolve file alias configuration")?;
                if let Some(manifest) = config.local_manifest() {
                    return Ok(LogTarget::File(manifest.identity()));
                }
                let resolved = config.resolve_source_in(roots).map(|(path, _)| path);
                // Keep diagnostics accessible when the source can no longer be read.
                LogTarget::File(source_path(resolved.as_deref().unwrap_or(path), cwd))
            },
            RunPluginLocation::Git(repository) => LogTarget::Repository(repository.descriptor()),
            RunPluginLocation::Yinz(tag) => LogTarget::Builtin(tag.to_string()),
        });
    }
    let probe = if name.starts_with("file:") {
        Some(
            yinz_runtime::plugin_location::run_plugin_from_url_with_cwd(name, Some(cwd.to_owned()))
                .context("resolve plugin URL")?,
        )
    } else {
        resolve_explicit_plugin_path(name, cwd)?.map(|path| RunPlugin {
            location: RunPluginLocation::File(path),
            relative_path: Path::new(name).is_relative().then(|| name.into()),
            ..Default::default()
        })
    };
    if let Some(run) = probe
        && let RunPluginLocation::File(path) = &run.location
    {
        // Only a manifest may redirect explicit history. A missing script still
        // owns its original diagnostics even if another root has a namesake.
        let declared = run.declared_path.as_ref().unwrap_or(path);
        match PluginConfig::select_file(&run, roots.clone()) {
            Ok(FileSelection::Manifest(manifest)) => {
                return Ok(LogTarget::File(manifest.identity()))
            },
            Ok(FileSelection::Steel(_)) => {},
            // Even a Scheme-suffixed directory requires a manifest. Keep the
            // selector's first error when that directory is in a fallback root.
            Err(_)
                if plugin_entry(declared) == PluginEntry::Steel
                    && !declared.is_dir()
                    && !run.relative_path.as_ref().is_some_and(|relative| {
                        roots.clone().any(|root| root.join(relative).is_dir())
                    }) => {},
            Err(error) => {
                // An extensionless link can name a Scheme source even though
                // the selector classifies only the literal declaration.
                if declared.extension().is_none() && declared.is_file() {
                    let source = source_path(declared, cwd);
                    if plugin_entry(&source) == PluginEntry::Steel {
                        return Ok(LogTarget::File(source));
                    }
                }
                return Err(error).context("resolve plugin manifest");
            },
        }
        return Ok(LogTarget::File(source_path(path, cwd)));
    }
    if name.contains(':') {
        let location =
            yinz_runtime::plugin_location::parse_plugin_location(name, Some(cwd.to_owned()))
                .context("resolve plugin log URL")?;
        return Ok(match location {
            RunPluginLocation::File(path) => LogTarget::File(source_path(&path, cwd)),
            RunPluginLocation::Git(repository) => LogTarget::Repository(repository.descriptor()),
            RunPluginLocation::Yinz(tag) => LogTarget::Builtin(tag.to_string()),
        });
    }
    let dir = dir.ok_or_else(|| {
        anyhow!("no plugin folder is configured; set `user_plugin_dir` in the Yinz config")
    })?;
    Ok(LogTarget::Legacy(
        crate::authoring::resolve_plugin_file(dir, name).map_err(anyhow::Error::msg)?,
    ))
}

pub fn log_target_tail(log_file: &Path, target: &LogTarget, lines: usize) -> Result<String> {
    let log = match std::fs::read_to_string(log_file) {
        Ok(log) => log,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            anyhow::bail!("no yinz log at {}", log_file.display())
        },
        Err(error) => {
            return Err(error).with_context(|| format!("failed to read {}", log_file.display()))
        },
    };
    let matching: Vec<_> = log
        .lines()
        .filter(|line| {
            let Some((_, json)) = line.split_once("[plugin-source:") else {
                return match target {
                    LogTarget::Legacy(path) => {
                        path.file_name()
                            .is_some_and(|name| line.contains(&*name.to_string_lossy()))
                            || path
                                .file_stem()
                                .and_then(|stem| stem.to_str())
                                .is_some_and(|stem| {
                                    yinz_runtime::consts::BUILTIN_PLUGIN_NAMES.contains(&stem)
                                        && line.contains(&format!("[steel:{stem}]"))
                                })
                    },
                    _ => false,
                };
            };
            let mut stream = serde_json::Deserializer::from_str(json).into_iter::<LogIdentity>();
            let Some(Ok(identity)) = stream.next() else {
                return false;
            };
            if !json[stream.byte_offset()..].starts_with(']') {
                return false;
            }
            match target {
                LogTarget::File(path) => {
                    identity.path.as_deref() == Some(path_identity(path).as_str())
                },
                LogTarget::Repository(repository) => {
                    identity.repository.as_ref() == Some(repository)
                },
                LogTarget::Builtin(tag) => identity.builtin.as_ref() == Some(tag),
                LogTarget::Legacy(path) => {
                    identity.path.as_ref().is_some_and(|source| {
                        source.rsplit('/').next()
                            == path
                                .file_name()
                                .map(|name| name.as_encoded_bytes().escape_ascii().to_string())
                                .as_deref()
                    }) || identity.builtin.as_deref().is_some_and(|tag| {
                        path.file_stem().and_then(|stem| stem.to_str()) == Some(tag)
                    })
                },
            }
        })
        .collect();
    let mut output = matching[matching.len().saturating_sub(lines.max(1))..].join("\n");
    if !output.is_empty() {
        output.push('\n');
    }
    Ok(output)
}

#[cfg(test)]
#[path = "unit/logs.rs"]
mod tests;
