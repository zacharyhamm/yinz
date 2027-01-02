#![forbid(unsafe_code)]

pub use yinz_types::agent::*;
pub mod codex;
pub mod hook_files;
pub mod hooks;
pub mod launch;
pub mod paths;
pub mod pi;
#[cfg(unix)]
pub mod registry;
pub mod report;
pub mod restart;
pub use restart::{restart_args, restart_with_prompt};

use std::path::{Path, PathBuf};
use yinz_errors::prelude::*;

/// What the host-side agent services read from the running installation, passed in rather than
/// looked up so they need nothing from the host runtime.
#[derive(Clone, Debug)]
pub struct AgentEnvironment {
    /// The local socket dir, including its contract suffix.
    pub socket_dir: PathBuf,
    pub log_dir: PathBuf,
    pub log_file: PathBuf,
    /// The platform's per-user data dir: where the pi extension is installed. Never the session
    /// data dir, which can be the system dir or `--data-dir`.
    pub xdg_data_dir: PathBuf,
    /// The running Yinz executable, when it could be resolved.
    pub server_binary: Option<PathBuf>,
    /// Create a directory, or check an existing one, so only this user can use it.
    pub ensure_secure_dir: fn(&Path) -> Result<()>,
}

impl AgentEnvironment {
    /// Where hook-report diagnostics go.
    pub fn report_log(&self) -> report::ReportLog {
        report::ReportLog {
            dir: self.log_dir.clone(),
            file: self.log_file.clone(),
            ensure_secure_dir: self.ensure_secure_dir,
        }
    }
}

/// An environment rooted at `root`, for tests: sockets under `root/run/cv1`, the log under
/// `root/log`, the XDG data dir at `root/data`, and directories created without the ownership
/// checks a real installation applies.
#[cfg(test)]
pub(crate) fn test_environment(root: &Path) -> AgentEnvironment {
    AgentEnvironment {
        socket_dir: root.join("run/cv1"),
        log_dir: root.join("log"),
        log_file: root.join("log/yinz.log"),
        xdg_data_dir: root.join("data"),
        server_binary: Some(PathBuf::from("/bin/yinz")),
        ensure_secure_dir: |path| std::fs::create_dir_all(path).context("create test directory"),
    }
}

#[cfg(test)]
#[path = "unit/agent_provider_fixture.rs"]
pub(crate) mod provider_fixture;

pub mod history;

#[cfg(test)]
#[path = "../../yinz-test-support/fixtures/hook_fixtures.rs"]
mod hook_fixtures;
