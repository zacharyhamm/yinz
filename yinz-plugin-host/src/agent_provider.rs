//! Offline provider discovery from builtin OpenCode metadata, manifest JSON, or Scheme.
use std::path::Path;
use yinz_runtime::errors::prelude::*;
use yinz_types::agent::provider::AgentProvider;

fn manifest_provider(path: &Path) -> Result<AgentProvider> {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        let (name, bytes) = yinz_config::plugin_manifest::read_agent_provider(path, None)?;
        let provider: AgentProvider = serde_json::from_slice(&bytes)
            .map_err(|error| anyhow!("invalid agent-provider JSON in {name:?}: {error}"))?;
        provider
            .validate()
            .map_err(|error| anyhow!("invalid agent-provider in {name:?}: {error}"))?;
        Ok(provider)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    bail!(
        "manifest plugins are unsupported on this platform: {}",
        path.display()
    )
}

/// Inspect embedded OpenCode metadata, manifest JSON, or Scheme in a supervised worker.
pub fn inspect_agent_provider(location: &str, data_dir: &Path) -> Result<AgentProvider> {
    if location == "yinz:agent-opencode" {
        return yinz_runtime::builtins::opencode::provider();
    }
    let _source_generation = if let Some(tag) = location.strip_prefix("yinz:") {
        let path = yinz_steel_builtins::builtin_path(data_dir, tag)?;
        yinz_steel_builtins::source_read_guard(&path)?
    } else {
        yinz_steel_builtins::source_read_guard(Path::new(location))?
    };
    let (path, source) = if let Some(tag) = location.strip_prefix("yinz:") {
        let path = yinz_steel_builtins::builtin_path(data_dir, tag)?;
        let source =
            crate::steel::preparation::read_entry(&crate::steel::source_root(&path, None)?)?;
        (path, source)
    } else {
        use yinz_types::input::plugins::{plugin_entry, PluginEntry, MANIFEST_NAME};
        let path = Path::new(location);
        // Preserve the literal manifest leaf for the no-follow open, even
        // when it links to a directory or a Scheme source.
        let meta = path.symlink_metadata().context("resolve agent plugin")?;
        if plugin_entry(path) == PluginEntry::Manifest && !meta.is_dir() {
            return manifest_provider(path);
        }
        if meta.is_dir() || (meta.is_symlink() && path.is_dir()) {
            return manifest_provider(&path.join(MANIFEST_NAME));
        }
        let path = path.canonicalize().context("resolve agent plugin")?;
        if !matches!(
            path.extension().and_then(|extension| extension.to_str()),
            Some("scm" | "ss" | "sld")
        ) {
            bail!("expected a Steel Scheme plugin (.scm, .ss or .sld), plugin.kdl or a plugin directory");
        }
        let source = yinz_plugin_authoring::limits::read_source(&path)?;
        (path, source)
    };
    yinz_plugin_authoring::worker::agent_provider(&path, &source)
}

#[cfg(test)]
#[path = "unit/agent_provider.rs"]
mod tests;
