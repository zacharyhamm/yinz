//! Native session fixture and permission ceiling.
pub use session::BuiltinSession;
mod session;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    io::Read,
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};
use yinz_runtime::errors::prelude::*;
use yinz_types::{authoring::PluginTestReport, data::PermissionType};

const OUTPUT_LIMIT: usize = 32 * 1024;

#[cfg(test)]
use yinz_types::authoring::{PluginTestKind, PluginTestResult};

pub fn binary() -> Result<PathBuf> {
    std::env::var_os("YINZ_TEST_WORKER_BINARY")
        .map(PathBuf::from)
        .or_else(|| yinz_runtime::own_binary::server_binary().cloned())
        .or_else(|| std::env::current_exe().ok())
        .context("locate installed yinz")
}

#[derive(Default)]
pub struct TestRunners<'a> {
    pub table: Option<&'a yinz_config::config::PluginRunners>,
    pub config_error: Option<&'a str>,
}

fn append_bounded(output: &mut String, text: &str) {
    output.push_str(text);
    if output.len() > OUTPUT_LIMIT {
        let mut start = output.len() - OUTPUT_LIMIT;
        while !output.is_char_boundary(start) {
            start += 1;
        }
        output.drain(..start);
    }
}

pub(crate) fn refuse_test(
    env: &crate::plugin_map::PluginEnv,
    request_id: &str,
    name: Option<&str>,
) -> Result<()> {
    let reason = if request_id.is_empty() || request_id.len() > 256 {
        "test request ID must contain 1 to 256 bytes".to_owned()
    } else if let Some(error) =
        name.and_then(|name| yinz_plugin_authoring::authoring::validated_name(name).err())
    {
        error
    } else {
        "Scheme plugin tests are no longer supported. Use the native tests for your plugin.kdl runner.".to_owned()
    };
    env.senders
        .send_plugin_event(
            env.plugin_id,
            env.client_id,
            env.generation,
            yinz_types::data::Event::CustomMessage(
                format!("__yinz_plugin_test:{request_id}"),
                serde_json::to_string(&Result::<PluginTestReport, String>::Err(reason))
                    .context("encode test refusal")?,
            ),
        )
        .context("deliver test refusal")
}

#[cfg(test)]
fn fixture_data() -> tempfile::TempDir {
    let data = tempfile::tempdir().unwrap();
    yinz_runtime::builtin_generation::install(data.path()).unwrap();
    data
}

/// Let the CLI reserve offline alias advice for names without a local test target.
#[derive(Serialize, Deserialize)]
struct ManifestInfo {
    path: PathBuf,
    runner: String,
    permissions: Vec<PermissionType>,
}

#[derive(Serialize, Deserialize)]
struct SessionManifest {
    url: String,
    fragment: String,
}

type PreparedManifest = std::result::Result<SessionManifest, String>;

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn read_manifest(path: PathBuf) -> Result<ManifestInfo> {
    let mut selection = yinz_config::plugins::ManifestSelection::new(path)?;
    let file = selection.read_file(None)?;
    Ok(ManifestInfo {
        path: selection.identity(),
        runner: selection.runner.context("missing manifest runner")?,
        permissions: file.manifest.permissions,
    })
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn read_manifest(_: PathBuf) -> Result<ManifestInfo> {
    bail!("manifest plugins are unsupported on this platform")
}

impl TestRunners<'_> {
    fn prepare(
        &self,
        info: ManifestInfo,
        allowed: Option<&[PermissionType]>,
    ) -> Result<SessionManifest> {
        check_manifest_permissions(&info.permissions, allowed)?;
        let url = url::Url::from_file_path(info.path)
            .map_err(|_| anyhow!("invalid manifest path"))?
            .to_string();
        let fragment = if info.runner == "exec" {
            String::new()
        } else {
            if let Some(error) = self.config_error {
                bail!("cannot load plugin_runners from config: {error}");
            }
            let runner = self
                .table
                .and_then(|table| table.get(&info.runner))
                .with_context(|| {
                    format!(
                        "unknown plugin runner {:?}; register it in plugin_runners",
                        info.runner
                    )
                })?;
            // Leave room for JSON escaping and the case in the same request.
            const MAX_FRAGMENT: usize = yinz_ipc::MAX_IPC_FRAME_LEN / 4;
            let bytes = std::iter::once(&runner.program)
                .chain(&runner.args)
                .chain(runner.env.keys())
                .chain(runner.env.values())
                .map(String::len)
                .sum::<usize>();
            anyhow::ensure!(
                bytes <= MAX_FRAGMENT,
                "plugin runner configuration exceeds test request limit"
            );
            let text = yinz_config::config::Config::test_runner_fragment(&info.runner, runner);
            anyhow::ensure!(
                text.len() <= MAX_FRAGMENT,
                "plugin runner configuration exceeds test request limit"
            );
            text
        };
        Ok(SessionManifest { url, fragment })
    }
}

// Set only in the dedicated test-server process. An empty list still imposes a ceiling.
static SERVER_CEILING: std::sync::OnceLock<Vec<PermissionType>> = std::sync::OnceLock::new();
const MAX_CEILING: usize = 8192;

#[doc(hidden)]
pub fn init_server_ceiling(mut args: impl Iterator<Item = String>) -> Result<()> {
    if let Some(input) = args.next() {
        anyhow::ensure!(
            input.len() <= MAX_CEILING && args.next().is_none(),
            "invalid permission list"
        );
        let permissions = serde_json::from_str(&input).context("decode caller permissions")?;
        SERVER_CEILING
            .set(permissions)
            .map_err(|_| anyhow!("caller permissions already set"))?;
    }
    Ok(())
}

pub(crate) fn server_ceiling() -> Option<&'static [PermissionType]> {
    SERVER_CEILING.get().map(Vec::as_slice)
}

pub(crate) fn check_manifest_permissions(
    grants: &[PermissionType],
    allowed: Option<&[PermissionType]>,
) -> Result<()> {
    if let Some(allowed) = allowed
        && let Some(missing) = grants.iter().find(|grant| !allowed.contains(grant))
    {
        bail!("manifest grants exceed the calling plugin's permissions: {missing:?}");
    }
    Ok(())
}
