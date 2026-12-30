use crate::owned_dir::OwnedDir;
use anyhow::Context;
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

pub struct TestRun(Arc<OwnedDir>);

#[derive(Clone, Copy)]
pub enum TestPolicy {
    Inherit,
    Check,
}

impl TestPolicy {
    /// CI must report snapshot mismatches and flaky tests even when the
    /// invoking shell accepts updates or successful retries.
    pub fn apply<'a>(self, run: &TestRun, command: xshell::Cmd<'a>) -> xshell::Cmd<'a> {
        match self {
            Self::Inherit => command,
            Self::Check => command
                .env("NEXTEST_FLAKY_RESULT", "fail")
                // Even a passing assertion removes its pending file. Redirect
                // those cleanups, and keep Cargo Insta's side files untouched.
                .env("INSTA_PENDING_DIR", run.temp_dir().join("insta-pending"))
                .env_remove("INSTA_CARGO_INSTA")
                .env_remove("INSTA_SNAPSHOT_REFERENCES_FILE")
                .env_remove("INSTA_WARNINGS_FILE")
                .env("INSTA_UPDATE", "no")
                .env("INSTA_FORCE_PASS", "0")
                .env_remove("INSTA_FORCE_UPDATE")
                .env_remove("INSTA_FORCE_UPDATE_SNAPSHOTS")
                // expect-test treats even an empty setting as an update request.
                .env_remove("UPDATE_EXPECT"),
        }
    }
}

/// Free memory a host must offer before fixtures go there. Containers often provide 64 MiB.
#[cfg(target_os = "linux")]
const MEMORY_ROOM: u64 = 4 << 30;

/// A private directory in memory for small fixtures that sync many files, or `None` where the
/// host has no suitable one. It is leased and reclaimed like the run directory, so a killed test
/// leaves nothing in memory. Tests reach it through `yinz_test_support::synced_fixture_parent`,
/// which falls back to the ordinary temporary directory.
pub fn memory_dir() -> Option<Arc<OwnedDir>> {
    #[cfg(target_os = "linux")]
    {
        let shared = Path::new("/dev/shm");
        if !is_roomy_tmpfs(shared) {
            return None;
        }
        // SAFETY: geteuid has no preconditions.
        lease_memory_dir(&shared.join(format!("yz-runs-{}", unsafe { libc::geteuid() })))
    }
    #[cfg(not(target_os = "linux"))]
    None
}

/// Lease a directory under `parent`. Memory only makes fixtures faster, so a host that refuses it,
/// such as a sandbox with a read-only `/dev/shm`, gets a notice instead of a failed test run.
#[cfg(target_os = "linux")]
fn lease_memory_dir(parent: &Path) -> Option<Arc<OwnedDir>> {
    let leased = OwnedDir::new(parent).and_then(|root| {
        root.inherit_lock()?;
        Ok(root)
    });
    match leased {
        Ok(root) => Some(root),
        Err(error) => {
            eprintln!(
                ">> Cannot keep test fixtures in memory under {}: {error}. Using the ordinary temporary directory.",
                parent.display()
            );
            None
        },
    }
}

/// Whether `path` is a tmpfs with [`MEMORY_ROOM`] free that programs can be run from.
#[cfg(target_os = "linux")]
fn is_roomy_tmpfs(path: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let Ok(path) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    let mut kind = std::mem::MaybeUninit::<libc::statfs>::uninit();
    let mut space = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: the path is NUL-terminated and each buffer holds the structure its call fills.
    if unsafe { libc::statfs(path.as_ptr(), kind.as_mut_ptr()) } != 0
        || unsafe { libc::statvfs(path.as_ptr(), space.as_mut_ptr()) } != 0
    {
        return false;
    }
    // SAFETY: both calls succeeded, so both buffers are filled.
    let (kind, space) = unsafe { (kind.assume_init(), space.assume_init()) };
    kind.f_type == libc::TMPFS_MAGIC
        && space.f_flag & libc::ST_NOEXEC == 0
        && space.f_bavail.saturating_mul(space.f_frsize) >= MEMORY_ROOM
}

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

    /// Snapshot once, before launching any tests. All nextest processes borrow this
    /// immutable generation, and the inherited run lease keeps it alive for them.
    /// Never link a mutable Cargo artifact into the run.
    pub fn retain_worker(&self, binary: &Path, strip: bool) -> anyhow::Result<PathBuf> {
        let directory = self.path().join("worker");
        std::fs::create_dir(&directory).context("create shared test worker directory")?;
        let worker = directory.join("yinz");
        if strip {
            let status = std::process::Command::new("strip")
                .args(["--strip-all", "-o"])
                .arg(&worker)
                .arg(binary)
                .status()
                .context("strip shared test worker with binutils")?;
            anyhow::ensure!(status.success(), "strip shared test worker: {status}");
        } else {
            std::fs::copy(binary, &worker).context("retain shared test worker generation")?;
        }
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
            "agent-stack",
            "busy-agent-guard",
            "status-publisher",
            "status-renderer",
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
