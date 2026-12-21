//! Git plugin descriptors and declarations that need a parsed URL.
use std::path::{Component, Path, PathBuf};
use url::Url;
use yinz_layout_types::git_plugin::{GitPlugin, GitRevision};
use yinz_layout_types::plugins::{plugin_entry, PluginEntry, DEFAULT_GIT_ENTRY};

pub(super) const INVALID_ENTRYPOINT: &str =
    "Scheme plugins (including implicit main.scm) are no longer supported. Specify an explicit relative plugin.kdl inside the repository";

/// Check a Git plugin declaration: its repository, entrypoint and revision.
pub fn validate_git_plugin(plugin: &GitPlugin) -> Result<(), &'static str> {
    if plugin.repo.is_empty() || plugin.repo.starts_with('-') || plugin.repo.contains('\0') {
        return Err("repo must be a nonempty path or Git remote");
    }
    if !plugin.is_local() {
        if plugin.repo.contains("://") {
            let url = Url::parse(&plugin.repo).map_err(|_| "invalid Git remote")?;
            if !matches!(url.scheme(), "https" | "http" | "ssh" | "git") || url.host_str().is_none()
            {
                return Err("unsupported Git transport");
            }
        } else if plugin.repo.contains("::")
            || plugin.repo.split(':').next().is_none_or(str::is_empty)
        {
            return Err("invalid SSH Git remote");
        }
    }
    if plugin_entry(&plugin.entrypoint) == PluginEntry::Steel {
        return Err(INVALID_ENTRYPOINT);
    }
    if plugin.entrypoint.as_os_str().is_empty()
        || plugin
            .entrypoint
            .components()
            .any(|part| !matches!(part, Component::Normal(_) | Component::CurDir))
        || !matches!(plugin_entry(&plugin.entrypoint), PluginEntry::Manifest)
    {
        return Err(
            "Specify a relative plugin.kdl path inside the repository, such as tools/plugin.kdl",
        );
    }
    if let Some(revision) = &plugin.revision {
        if plugin.is_local() {
            return Err("local repositories cannot select a branch, tag or commit");
        }
        let (_, value) = revision.property();
        if value.is_empty() || value.starts_with('-') || value.contains('\0') {
            return Err("revision must be nonempty");
        }
        if !matches!(revision, GitRevision::Commit(_))
            && (value.contains("..")
                || value.contains("@{")
                || value.contains("//")
                || value
                    .chars()
                    .any(|c| c.is_control() || c.is_whitespace() || "~^:?*[\\".contains(c))
                || value.split('/').any(|part| {
                    part.is_empty()
                        || part.starts_with('.')
                        || part.ends_with('.')
                        || part.ends_with(".lock")
                }))
        {
            return Err("branch and tag must be valid Git reference names");
        }
        if matches!(revision, GitRevision::Commit(_))
            && (!(7..=64).contains(&value.len())
                || !value.bytes().all(|byte| byte.is_ascii_hexdigit()))
        {
            return Err("commit must be a hexadecimal commit ID");
        }
    }
    Ok(())
}

/// Parse a `git://plugin?...` descriptor, as written by [`GitPlugin::descriptor`], and validate
/// it. Missing entries retain their retired spelling for validation.
pub fn git_plugin_from_descriptor(value: &str) -> Result<GitPlugin, &'static str> {
    let plugin = parse_descriptor(value)?;
    validate_git_plugin(&plugin)?;
    Ok(plugin)
}

pub(super) fn parse_descriptor(value: &str) -> Result<GitPlugin, &'static str> {
    let url = Url::parse(value).map_err(|_| "invalid Git plugin descriptor")?;
    if url.scheme() != "git"
        || url.host_str() != Some("plugin")
        || url.path() != ""
        || url.fragment().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some()
    {
        return Err("invalid Git plugin descriptor");
    }
    let mut repo = None;
    let mut entrypoint = None;
    let mut revision = None;
    for (key, value) in url.query_pairs() {
        match key.as_ref() {
            "repo" if repo.is_none() => repo = Some(value.into_owned()),
            "entrypoint" if entrypoint.is_none() => {
                entrypoint = Some(PathBuf::from(value.as_ref()))
            },
            "branch" | "tag" | "commit" if revision.is_none() => {
                revision = Some(match key.as_ref() {
                    "branch" => GitRevision::Branch(value.into_owned()),
                    "tag" => GitRevision::Tag(value.into_owned()),
                    _ => GitRevision::Commit(value.into_owned()),
                })
            },
            _ => return Err("unknown or duplicate Git plugin property"),
        }
    }
    let plugin = GitPlugin {
        repo: repo.ok_or("Git plugin requires repo")?,
        entrypoint: entrypoint.unwrap_or_else(|| Path::new(DEFAULT_GIT_ENTRY).to_owned()),
        revision,
    };
    Ok(plugin)
}
