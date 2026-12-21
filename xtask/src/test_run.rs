use crate::owned_dir::OwnedDir;
use anyhow::Context;
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

pub struct TestRun(Arc<OwnedDir>);

/// Call in the serial test driver: fixtures and child servers must start with private directories.
pub fn private_creation_mask() {
    // SAFETY: umask has no memory preconditions; the CLI sets it before launching test processes.
    unsafe { libc::umask(0o077) };
}

impl TestRun {
    pub fn new() -> anyhow::Result<Self> {
        // /tmp stays short on macOS too: its default temp_dir can exhaust sun_path.
        // SAFETY: geteuid has no preconditions.
        let parent = std::env::var_os("YINZ_TEST_TMPDIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| {
                std::path::PathBuf::from(format!("/tmp/yz-runs-{}", unsafe { libc::geteuid() }))
            });
        let root = OwnedDir::new(&parent).context("failed to create the test run directory")?;
        root.inherit_lock()
            .context("failed to pass the test run lease to child processes")?;
        std::fs::create_dir(root.path().join("tmp"))
            .context("failed to create the test run's temporary directory")?;
        println!(
            ">> Temporary test files: {} (removed when the runner finishes)",
            root.path().display()
        );
        Ok(Self(root))
    }

    pub fn path(&self) -> &Path {
        self.0.path()
    }

    pub fn temp_dir(&self) -> PathBuf {
        self.path().join("tmp")
    }

    fn witness(&self, worker: &Path) -> anyhow::Result<()> {
        use std::os::unix::fs::MetadataExt;
        let meta = worker.symlink_metadata().context("inspect test worker")?;
        let lease = self.0.inherited_lease_fd().context("test run lease")?;
        let tree = crate::project_root()
            .canonicalize()
            .context("canonical worktree")?;
        let receipt = format!("{} {} {lease}\n{}", meta.dev(), meta.ino(), tree.display());
        std::fs::write(worker.with_extension("receipt"), receipt).context("retain worker identity")
    }

    pub fn retain_reference(&self, binary: &Path, name: &str) -> anyhow::Result<PathBuf> {
        let history = self.path().join("worker").join(name);
        std::fs::copy(binary, &history).context("retain Steel test worker")?;
        self.witness(&history)?;
        Ok(history)
    }

    /// Snapshot once, before launching any tests. All nextest processes borrow this
    /// immutable generation, and the inherited run lease keeps it alive for them.
    /// Never link a mutable Cargo artifact into the run.
    pub fn retain_worker(&self, binary: &Path) -> anyhow::Result<PathBuf> {
        let directory = self.path().join("worker");
        std::fs::create_dir(&directory).context("create shared test worker directory")?;
        let worker = directory.join("yinz");
        std::fs::copy(binary, &worker).context("retain shared test worker generation")?;
        println!(">> Shared test worker generation: {}", worker.display());
        self.witness(&worker)?;
        Ok(worker)
    }

    pub fn retain_rust_clock(&self, sh: &xshell::Shell) -> anyhow::Result<PathBuf> {
        use xshell::cmd;
        let cargo = crate::cargo()?;
        cmd!(sh, "{cargo} build --locked -p rust-clock --bin rust-clock")
            .run()
            .context("build Rust clock example")?;
        let clock = self.path().join("worker/rust-clock");
        std::fs::copy(
            crate::project_root().join("target/debug/rust-clock"),
            &clock,
        )
        .context("retain Rust clock example")?;
        Ok(clock)
    }

    pub fn retain_examples(&self, sh: &xshell::Shell) -> anyhow::Result<PathBuf> {
        use xshell::cmd;
        let cargo = crate::cargo()?;
        cmd!(
            sh,
            "{cargo} build --locked --offline -p rust-plugin-examples --bins"
        )
        .run()
        .context("build standalone plugin examples")?;
        let dir = self.path().join("worker/examples");
        std::fs::create_dir(&dir).context("create retained examples directory")?;
        for name in [
            "marker-project",
            "palette-table",
            "notification-policy",
            "agent-waiting",
            "forms",
            "custom-web",
        ] {
            std::fs::copy(
                crate::project_root().join("target/debug").join(name),
                dir.join(name),
            )
            .with_context(|| format!("retain {name}"))?;
        }
        Ok(dir)
    }

    pub fn retain_sdk_runner(&self, sh: &xshell::Shell) -> anyhow::Result<PathBuf> {
        use xshell::cmd;
        let cargo = crate::cargo()?;
        cmd!(sh, "{cargo} build --locked --offline -p yinz-plugin-sdk --bin sdk_runner --features test-support,ui")
            .run()
            .context("build SDK conformance runner")?;
        let peer = self.path().join("worker/sdk_runner");
        std::fs::copy(crate::project_root().join("target/debug/sdk_runner"), &peer)
            .context("retain SDK conformance runner")?;
        Ok(peer)
    }

    pub fn retain_v1_runner(&self, sh: &xshell::Shell) -> anyhow::Result<PathBuf> {
        use xshell::cmd;
        let cargo = crate::cargo()?;
        cmd!(sh, "{cargo} build --locked --offline -p yinz-plugin-protocol --bin v1_runner --features test-support")
            .run()
            .context("build public protocol test runner")?;
        let peer = self.path().join("worker/v1_runner");
        std::fs::copy(crate::project_root().join("target/debug/v1_runner"), &peer)
            .context("retain public protocol test runner")?;

        Ok(peer)
    }
}

#[cfg(test)]
#[path = "unit/test_run.rs"]
mod tests;
