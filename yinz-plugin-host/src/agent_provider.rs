//! Offline provider discovery from manifest JSON.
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

/// Inspect manifest JSON.
pub fn inspect_agent_provider(location: &str, _data_dir: &Path) -> Result<AgentProvider> {
    yinz_runtime::plugin_location::validate_path(Path::new(location))?;
    if let Some(tag) = location.strip_prefix("yinz:") {
        yinz_runtime::builtins::lookup(tag)
            .with_context(|| format!("unknown builtin plugin '{tag}'"))?;
        bail!("builtin plugin '{tag}' has no agent-provider manifest");
    }
    let _source_generation =
        yinz_runtime::builtin_generation::source_read_guard(Path::new(location))?;
    let path = yinz_plugin_authoring::manifest::file(Path::new(location))?;
    anyhow::ensure!(
        yinz_plugin_authoring::manifest::explicit(&path),
        "expected plugin.kdl or a plugin directory"
    );
    manifest_provider(&path)
}

#[cfg(test)]
#[path = "unit/agent_provider.rs"]
mod tests;
