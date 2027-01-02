//! Decode plugin locations using host path expansion.

#![forbid(unsafe_code)]

use std::path::Path;
use std::{collections::BTreeMap, path::PathBuf};
use url::Url;
use yinz_layout_types::{
    layout::{
        PluginAlias, PluginUserConfiguration, RunPlugin, RunPluginLocation, RunPluginOrAlias,
    },
    plugins::{PluginAliases, PluginTag, PluginsConfigError},
};

mod git_plugin;
mod layout;
pub use git_plugin::{git_plugin_from_descriptor, validate_git_plugin};
pub use layout::*;

pub fn validate_path(path: &Path) -> Result<(), PluginsConfigError> {
    use yinz_layout_types::plugins::{plugin_entry, PluginEntry};
    if plugin_entry(path) == PluginEntry::Steel {
        return Err(PluginsConfigError::UnsupportedSchemePlugin(
            path.display().to_string(),
        ));
    }
    Ok(())
}

pub fn is_git_descriptor(name: &str) -> bool {
    name.get(..6)
        .is_some_and(|scheme| scheme.eq_ignore_ascii_case("git://"))
}

/// Check the original selector before an alias can hide a retired entrypoint.
pub fn validate_selector(name: &str) -> Result<(), PluginsConfigError> {
    check_selector(name, true)
}

/// [`validate_selector`] by the text alone. The filesystem and the environment are not read, so
/// the same text gets the same answer on every host.
pub fn validate_selector_text(name: &str) -> Result<(), PluginsConfigError> {
    check_selector(name, false)
}

fn check_selector(name: &str, resolve: bool) -> Result<(), PluginsConfigError> {
    if is_git_descriptor(name) {
        return git_location(name).map(|_| ());
    }
    validate_path(Path::new(name))?;
    if name.contains(':')
        && let Err(error @ PluginsConfigError::UnsupportedSchemePlugin(_)) =
            parse_location(name, None, resolve)
    {
        return Err(error);
    }
    Ok(())
}

pub fn git_location(descriptor: &str) -> Result<RunPluginLocation, PluginsConfigError> {
    let invalid = |reason: &'static str| PluginsConfigError::InvalidRepository(reason.into());
    let plugin = git_plugin::parse_descriptor(descriptor).map_err(invalid)?;
    validate_path(&plugin.entrypoint)?;
    validate_git_plugin(&plugin).map_err(invalid)?;
    Ok(RunPluginLocation::Git(plugin))
}

pub fn validate_run(run: &RunPlugin) -> Result<(), PluginsConfigError> {
    for path in run.declared_path.iter().chain(&run.relative_path) {
        validate_path(path)?;
    }
    match &run.location {
        RunPluginLocation::File(path) => validate_path(path),
        RunPluginLocation::Git(git) => validate_path(&git.entrypoint),
        RunPluginLocation::Yinz(tag) => validate_path(Path::new(tag.as_str())),
    }
}

pub fn validate_request(request: &RunPluginOrAlias) -> Result<(), PluginsConfigError> {
    match request {
        RunPluginOrAlias::RunPlugin(run) => validate_run(run),
        RunPluginOrAlias::Alias(alias) => {
            check_selector(&alias.name, false)?;
            if let Some(run) = &alias.run_plugin {
                validate_run(run)?;
            }
            Ok(())
        },
    }
}

/// The URL a plugin location names; the host keys plugin data and identities by it.
pub fn location_url(location: &RunPluginLocation) -> Url {
    let url = match location {
        RunPluginLocation::File(path) if path.to_str().is_none() => location.to_string(),
        RunPluginLocation::File(_) => format!("file:{location}"),
        RunPluginLocation::Yinz(tag) => format!("yinz:{}", tag),
        RunPluginLocation::Git(plugin) => plugin.descriptor(),
    };
    Url::parse(&url).unwrap()
}

/// Render a URL parse failure as before, with the error's variant name.
fn invalid_url(error: url::ParseError) -> PluginsConfigError {
    PluginsConfigError::InvalidUrl(format!("{error:?}"))
}

pub fn run_plugin_or_alias_from_url(
    url: &str,
    configuration: &Option<BTreeMap<String, String>>,
    alias_dict: Option<&PluginAliases>,
    cwd: Option<PathBuf>,
) -> Result<RunPluginOrAlias, String> {
    let mut plugin = plugin_or_alias(url, configuration, run_plugin_from_url_with_cwd(url, cwd))?;
    plugin.populate_run_plugin_if_needed(alias_dict.unwrap_or(&PluginAliases::default()));
    validate_request(&plugin).map_err(|error| error.to_string())?;
    Ok(plugin)
}

/// [`run_plugin_or_alias_from_url`] for another host; see [`run_plugin_from_url_unresolved`].
pub fn run_plugin_or_alias_from_url_unresolved(
    url: &str,
    configuration: &Option<BTreeMap<String, String>>,
) -> Result<RunPluginOrAlias, String> {
    plugin_or_alias(
        url,
        configuration,
        run_plugin_from_url_unresolved(url, None),
    )
}

fn plugin_or_alias(
    url: &str,
    configuration: &Option<BTreeMap<String, String>>,
    parsed: Result<RunPlugin, PluginsConfigError>,
) -> Result<RunPluginOrAlias, String> {
    match parsed {
        Ok(plugin) => Ok(RunPluginOrAlias::RunPlugin(RunPlugin {
            configuration: configuration
                .as_ref()
                .map(|c| PluginUserConfiguration::new(c.clone()))
                .unwrap_or_default(),
            ..plugin
        })),
        Err(PluginsConfigError::InvalidUrlScheme(_)) | Err(PluginsConfigError::InvalidUrl(..)) => {
            Ok(RunPluginOrAlias::Alias(PluginAlias::new(
                url,
                configuration,
                None,
            )))
        },
        Err(e) => Err(format!("Failed to parse plugin location {url}: {}", e)),
    }
}
pub fn run_plugin_from_url(url: &str) -> Result<RunPlugin, PluginsConfigError> {
    run_plugin_from_url_with_cwd(url, None)
}
pub fn parse_plugin_location(
    location: &str,
    cwd: Option<PathBuf>,
) -> Result<RunPluginLocation, PluginsConfigError> {
    crate::parse_plugin_location_with_relative(location, cwd).map(|(location, _)| location)
}
pub fn parse_plugin_location_with_relative(
    location: &str,
    cwd: Option<PathBuf>,
) -> Result<(RunPluginLocation, Option<PathBuf>), PluginsConfigError> {
    run_plugin_from_url_with_cwd(location, cwd)
        .map(|plugin| (plugin.location, plugin.relative_path))
}

pub fn run_plugin_from_url_with_cwd(
    location: &str,
    cwd: Option<PathBuf>,
) -> Result<RunPlugin, PluginsConfigError> {
    parse_location(location, cwd, true)
}

/// Decode a location for another host without consulting this host's filesystem or home.
/// A relative location is joined onto `cwd`, itself a directory on that host.
pub fn run_plugin_from_url_unresolved(
    location: &str,
    cwd: Option<PathBuf>,
) -> Result<RunPlugin, PluginsConfigError> {
    parse_location(location, cwd, false)
}

fn file_path(raw: &str, decoded: &str) -> PathBuf {
    // Relative file locations are literal paths, including percent signs.
    PathBuf::from(if raw.starts_with('/') { decoded } else { raw })
}

fn parse_location(
    location: &str,
    cwd: Option<PathBuf>,
    resolve: bool,
) -> Result<RunPlugin, PluginsConfigError> {
    if !is_git_descriptor(location) {
        validate_path(Path::new(location))?;
    }
    let url = Url::parse(location);
    let path = url.as_ref().map(|url| url.path()).unwrap_or(location);
    let decoded_path = percent_encoding::percent_decode_str(path)
        .decode_utf8_lossy()
        .into_owned();

    use yinz_layout_types::plugins::{plugin_entry, PluginEntry};
    if plugin_entry(std::path::Path::new(&decoded_path)) == PluginEntry::Lua {
        return Err(PluginsConfigError::UnsupportedLuaPlugin(
            location.to_owned(),
        ));
    }
    let url = url.map_err(invalid_url)?;
    if url.scheme() == "yinz" {
        validate_path(Path::new(&decoded_path))?;
    }
    match url.scheme() {
        "git" => Ok(RunPlugin {
            location: git_location(location)?,
            ..Default::default()
        }),
        "yinz" => Ok(RunPlugin {
            location: RunPluginLocation::Yinz(PluginTag::new(decoded_path)),
            ..Default::default()
        }),
        "file" => {
            // Preserve the relative spelling for the user-plugin-directory fallback.
            let (_, raw_path) = location.split_once(':').expect("a valid URL has a scheme");
            let is_relative = !raw_path.starts_with(['/', '~']);
            let path = file_path(raw_path, &decoded_path);
            let path = if resolve {
                expand_plugin_path(path)
            } else {
                path
            };
            // A deferred home or variable path is absolute on the host that expands it, so it
            // ignores `cwd`.
            let deferred = !resolve && raw_path.starts_with(['~', '$']);
            let relative = (is_relative && !deferred).then(|| path.clone());
            let path = match cwd {
                Some(cwd) if !deferred => cwd.join(&path),
                _ => path,
            };
            // Wasm plugins parse locations too, without access to the host filesystem.
            #[cfg(not(target_arch = "wasm32"))]
            let path = if resolve && path.is_relative() {
                std::env::current_dir()
                    .map_err(|_| PluginsConfigError::InvalidPluginLocation(path.clone()))?
                    .join(path)
            } else {
                path
            };
            validate_path(&path)?;
            let declared_path = Some(path.clone());
            #[cfg(not(target_arch = "wasm32"))]
            let path = if resolve {
                canonical_location(path)
            } else {
                path
            };
            validate_path(&path)?;
            Ok(RunPlugin {
                location: RunPluginLocation::File(path),
                relative_path: relative,
                declared_path,
                ..Default::default()
            })
        },
        // Plugins are never downloaded. Refuse remote urls here, everywhere a plugin url is
        // read (config, layouts, hooks, the CLI and a plugin loading another), rather than
        // letting them fall through to an alias lookup that names nothing.
        "https" | "http" => Err(PluginsConfigError::RemotePluginUnsupported(url.to_string())),
        _ => Err(PluginsConfigError::InvalidUrlScheme(url.to_string())),
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn canonical_location(path: PathBuf) -> PathBuf {
    use yinz_layout_types::plugins::{plugin_entry, PluginEntry, MANIFEST_NAME};
    if plugin_entry(&path) == PluginEntry::Manifest {
        // Preserve the reader's final-component policy even for location-only callers.
        return path
            .parent()
            .and_then(|dir| dir.canonicalize().ok())
            .map(|dir| dir.join(MANIFEST_NAME))
            .unwrap_or(path);
    }
    path.canonicalize().unwrap_or(path)
}

/// Refresh an incoming launch request without changing identities of running instances.
#[cfg(not(target_arch = "wasm32"))]
pub fn refresh_file_identity(request: &mut RunPluginOrAlias) {
    let plugin = match request {
        RunPluginOrAlias::RunPlugin(plugin) => Some(plugin),
        RunPluginOrAlias::Alias(alias) => alias.run_plugin.as_mut(),
    };
    if let Some(plugin) = plugin
        && let RunPluginLocation::File(location) = &mut plugin.location
    {
        let declared = path_on_this_host(plugin.declared_path.as_ref().unwrap_or(location));
        *location = if validate_path(&declared).is_err() {
            declared
        } else {
            canonical_location(declared)
        };
    }
}

/// A declared file location on the machine loading it. A remote CLI defers home expansion to
/// that host, leaving the path relative; an absolute one is final and taken literally.
pub fn path_on_this_host(declared: &std::path::Path) -> PathBuf {
    if declared.is_relative() {
        expand_plugin_path(declared.to_owned())
    } else {
        declared.to_owned()
    }
}

/// Expand a plugin path using the home directory of the machine loading it.
fn expand_plugin_path(path: PathBuf) -> PathBuf {
    let Some(text) = path.to_str() else {
        return path;
    };
    match shellexpand::full(text) {
        Ok(expanded) => PathBuf::from(expanded.as_ref()),
        Err(e) => {
            log::error!("Failed to shell expand plugin path: {}", e);
            path
        },
    }
}

#[cfg(test)]
#[path = "unit/lib_remote_plugin_tests.rs"]
mod remote_plugin_tests;

#[cfg(test)]
#[path = "unit/lib_retired_script_tests.rs"]
mod retired_script_tests;

/// Resolve a declaration's local repository against the active configuration directory.
pub fn resolve_repository_path(
    plugin: &mut yinz_layout_types::git_plugin::GitPlugin,
    base: &std::path::Path,
) -> Result<(), PluginsConfigError> {
    if plugin.repo.is_empty() || plugin.repo == "file:" {
        return Err(PluginsConfigError::InvalidRepository(
            "repo must not be empty".into(),
        ));
    }
    if let Some(raw) = plugin.repo.strip_prefix("file:") {
        let url = Url::parse(&plugin.repo).map_err(invalid_url)?;
        if url.host_str().is_some_and(|host| host != "localhost") {
            return Err(PluginsConfigError::InvalidRepository(
                "file URLs must refer to the local machine".into(),
            ));
        }
        // Only the entrypoint selects a plugin. The repository can have any suffix.
        let decoded = percent_encoding::percent_decode_str(url.path()).decode_utf8_lossy();
        let path = expand_plugin_path(file_path(raw, &decoded));
        plugin.repo = base.join(path).to_string_lossy().into_owned();
    } else if plugin.is_local() {
        let path = expand_plugin_path(PathBuf::from(&plugin.repo));
        plugin.repo = base.join(path).to_string_lossy().into_owned();
    }
    validate_git_plugin(plugin).map_err(|error| PluginsConfigError::InvalidRepository(error.into()))
}

#[cfg(test)]
#[path = "unit/git_plugins.rs"]
mod git_plugins;

#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "unit/file_identity.rs"]
mod file_identity;
