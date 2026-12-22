//! The path of the running Yinz executable.

use std::path::PathBuf;

/// Resolve before a package upgrade unlinks the running executable. Shared by
/// supervisors, hook payloads and plugin helpers that re-exec this server's binary.
pub fn server_binary() -> Option<&'static PathBuf> {
    static BINARY: std::sync::LazyLock<Option<PathBuf>> =
        std::sync::LazyLock::new(|| match std::env::current_exe() {
            Ok(path) => Some(path),
            Err(e) => {
                log::warn!("Could not resolve our own binary ({e}); re-execution is unavailable.");
                None
            },
        });
    BINARY.as_ref()
}

/// A path that starts the image this process runs, for a child that has to match it.
///
/// A long-lived process can outlive an install. On Linux `current_exe()` then ends in " (deleted)",
/// which cannot be spawned, so this names the running image itself. The link is resolved in the
/// child, so pass it only to a direct spawn. Elsewhere this is the executable's path, which an
/// install may have replaced.
pub fn running_image() -> std::io::Result<PathBuf> {
    if cfg!(target_os = "linux") {
        Ok(PathBuf::from("/proc/self/exe"))
    } else {
        std::env::current_exe()
    }
}

#[cfg(unix)]
pub mod generation_identity;

/// Owns the retained running executable. There is no path-based constructor.
#[cfg(unix)]
#[derive(Debug)]
pub struct VerifiedImage {
    path: PathBuf,
    #[cfg(not(target_os = "linux"))]
    _directory: tempfile::TempDir,
}

#[cfg(unix)]
impl VerifiedImage {
    /// Called under the installation lock before loading builtin sources.
    pub fn retain_current() -> anyhow::Result<Self> {
        use anyhow::Context;
        anyhow::ensure!(
            std::env::var_os("YINZ_TEST_WORKER_BINARY").is_none(),
            "explicit worker override"
        );
        let binary = server_binary().context("resolve running executable")?;
        generation_identity::verify(binary)?;
        #[cfg(target_os = "linux")]
        let image = Self {
            path: format!("/proc/{}/exe", std::process::id()).into(),
        };
        #[cfg(not(target_os = "linux"))]
        let image = {
            let directory = tempfile::Builder::new()
                .prefix("yinz-worker-generation-")
                .tempdir()
                .context("create private worker generation")?;
            let path = directory.path().join("yinz");
            std::fs::copy(binary, &path).context("retain worker executable generation")?;
            Self {
                path,
                _directory: directory,
            }
        };
        image.checked_path()?;
        Ok(image)
    }

    pub fn checked_path(&self) -> anyhow::Result<&std::path::Path> {
        generation_identity::verify(&self.path)?;
        Ok(&self.path)
    }
}
