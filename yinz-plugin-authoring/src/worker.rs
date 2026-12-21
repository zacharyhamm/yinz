//! Executable pinning and bounded subprocess supervision.
use std::{
    io::{Read, Write},
    os::{fd::AsRawFd, unix::process::CommandExt},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};
use yinz_runtime::errors::prelude::*;
use yinz_runtime::own_binary::{generation_identity, VerifiedImage};

/// Call while holding the installation's shared data lock, before snapshotting
/// builtin sources or pinning workers. Explicit test executables are independent
/// of the native test launcher and are validated by their fixture instead.
pub fn verify_server_generation() -> Result<()> {
    if std::env::var_os("YINZ_COMPILATION_WORKER").is_some() {
        return Ok(());
    }
    generation_identity::verify(&unpinned_server_executable()?)
}

/// The bound on every request and response, in bytes: an IPC frame.
pub const MAX: usize = yinz_runtime::consts::MAX_IPC_FRAME_LEN;
#[cfg(test)]
const DEADLINE: Duration = Duration::from_secs(30);

pub fn server_executable() -> Result<PathBuf> {
    if let Some(pinned) = PINNED_EXECUTABLE
        .lock()
        .to_anyhow()
        .context("read worker executable generation")?
        .upgrade()
    {
        return Ok(pinned.path.clone());
    }
    unpinned_server_executable()
}

fn unpinned_server_executable() -> Result<PathBuf> {
    let binary = std::env::var_os("YINZ_COMPILATION_WORKER")
        .map(PathBuf::from)
        .or_else(|| yinz_runtime::own_binary::server_binary().cloned())
        .context("resolve server executable")?;
    // Direct cargo/libtest launches must opt in with the freshly built executable.
    if binary.parent().is_some_and(|dir| dir.ends_with("deps")) {
        bail!("test launcher must supply YINZ_COMPILATION_WORKER; use cargo x test");
    }
    Ok(binary)
}

static PINNED_EXECUTABLE: std::sync::Mutex<std::sync::Weak<PinnedExecutable>> =
    std::sync::Mutex::new(std::sync::Weak::new());

/// Keeps future worker launches on the live server's build after installation
/// publication. The plugin thread retains this guard through worker shutdown.
/// Test runners can instead own a shared snapshot for all their test processes.
#[derive(Debug)]
pub struct PinnedExecutable {
    image: Option<std::sync::Arc<VerifiedImage>>,
    path: PathBuf,
    _directory: Option<tempfile::TempDir>,
    /// Set on a test server's companion. Keeps the pin that owns `path` alive.
    companion_of: Option<std::sync::Arc<PinnedExecutable>>,
}

impl PinnedExecutable {
    /// Lets an in-process test server run SDK builtins from this executable, which stands in
    /// for the server binary the test process is not. The server OS backend selects it in
    /// code; a verified image needs no companion and stays as it is.
    #[doc(hidden)]
    pub fn into_test_companion(self: std::sync::Arc<Self>) -> std::sync::Arc<Self> {
        if self.image.is_some() || self.is_test_companion() {
            return self;
        }
        std::sync::Arc::new(Self {
            image: None,
            path: self.path.clone(),
            _directory: None,
            companion_of: Some(self),
        })
    }
    #[doc(hidden)]
    pub fn is_test_companion(&self) -> bool {
        self.companion_of.is_some()
    }
    pub fn path(&self) -> &Path {
        &self.path
    }
    pub fn verified_image(&self) -> Result<bool> {
        if let Some(image) = &self.image {
            anyhow::ensure!(image.checked_path()? == self.path, "worker image changed");
        }
        Ok(self.image.is_some())
    }
    pub fn image(&self) -> Option<std::sync::Arc<VerifiedImage>> {
        self.image.clone()
    }
}

pub fn pin_server_executable() -> Result<std::sync::Arc<PinnedExecutable>> {
    let mut existing = PINNED_EXECUTABLE
        .lock()
        .to_anyhow()
        .context("lock worker executable generation")?;
    let installed = std::env::var_os("YINZ_COMPILATION_WORKER").is_none();
    if installed {
        verify_server_generation()?;
    }
    if let Some(pinned) = existing.upgrade() {
        anyhow::ensure!(
            installed == pinned.verified_image()?,
            "worker executable origin changed while pinned"
        );
        return Ok(pinned);
    }
    let pinned = if installed {
        let image = std::sync::Arc::new(VerifiedImage::retain_current()?);
        PinnedExecutable {
            path: image.checked_path()?.to_owned(),
            image: Some(image),
            _directory: None,
            companion_of: None,
        }
    } else {
        let test_generation = std::env::var_os("YINZ_TEST_WORKER_GENERATION");
        pin_executable(
            &unpinned_server_executable()?,
            test_generation.as_deref().map(Path::new),
        )?
    };
    let pinned = std::sync::Arc::new(pinned);
    *existing = std::sync::Arc::downgrade(&pinned);
    Ok(pinned)
}

fn pin_executable(binary: &Path, test_generation: Option<&Path>) -> Result<PinnedExecutable> {
    if let Some(generation) = test_generation {
        let generation = generation
            .canonicalize()
            .context("resolve shared test worker generation")?;
        if binary
            .canonicalize()
            .context("resolve test worker executable")?
            == generation
        {
            // cargo x made a detached copy before launching tests. Its run lease
            // owns cleanup, even when a test exits without unwinding server threads.
            // Copying here would allocate a full debug binary per nextest process.
            return Ok(PinnedExecutable {
                image: None,
                path: generation,
                _directory: None,
                companion_of: None,
            });
        }
    }
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::MetadataExt;
        let source = std::fs::metadata(binary).context("inspect worker executable")?;
        let running =
            std::fs::metadata("/proc/self/exe").context("inspect running server executable")?;
        if source.dev() == running.dev() && source.ino() == running.ino() {
            // This resolves the running inode, even after its installed path is
            // replaced. The parent outlives every supervised worker.
            return Ok(PinnedExecutable {
                image: None,
                path: format!("/proc/{}/exe", std::process::id()).into(),
                _directory: None,
                companion_of: None,
            });
        }
    }
    let directory = tempfile::Builder::new()
        .prefix("yinz-worker-generation-")
        .tempdir()
        .context("create private worker generation")?;
    let path = directory.path().join("yinz");
    std::fs::copy(binary, &path).context("retain worker executable generation")?;
    Ok(PinnedExecutable {
        image: None,
        path,
        _directory: Some(directory),
        companion_of: None,
    })
}

/// How many workers this process has spawned. Tests assert deltas against it, never
/// absolutes: under `cargo test` every test in the binary shares the counter.
static SPAWNS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

pub fn spawn_count() -> usize {
    SPAWNS.load(std::sync::atomic::Ordering::Relaxed)
}

struct Reap(Child, bool);
impl Drop for Reap {
    fn drop(&mut self) {
        // All worker descendants share this process group.
        if self.1 {
            unsafe {
                libc::kill(-(self.0.id() as i32), libc::SIGKILL);
            }
        }
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn nonblocking(fd: &impl AsRawFd) -> Result<()> {
    // These are our newly created pipes, with no other users of their flags.
    let flags = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GETFL) };
    if flags < 0
        || unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0
    {
        return Err(std::io::Error::last_os_error()).context("set worker pipe nonblocking");
    }
    Ok(())
}

fn drain(pipe: &mut impl Read, bytes: &mut Vec<u8>) -> Result<bool> {
    let mut buffer = [0; 8192];
    // One chunk per turn keeps the deadline effective even for an endless writer.
    match pipe.read(&mut buffer) {
        Ok(0) => Ok(true),
        Ok(n) => {
            if n > MAX - bytes.len() {
                bail!("worker output exceeds frame limit");
            }
            bytes.extend_from_slice(&buffer[..n]);
            Ok(false)
        },
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
            ) =>
        {
            Ok(false)
        },
        Err(error) => Err(error).context("read worker output"),
    }
}

#[cfg(test)]
fn exchange(command: &mut Command, input: &[u8], timeout: Duration) -> Result<serde_json::Value> {
    exchange_cancel(command, input, timeout, None)
}

pub fn exchange_cancel<T: serde::de::DeserializeOwned>(
    command: &mut Command,
    input: &[u8],
    timeout: Duration,
    cancel: Option<&std::sync::atomic::AtomicBool>,
) -> Result<T> {
    let (status, output, errors) = supervise_cancel(command, input, timeout, cancel)?;
    if !status.success() {
        bail!(
            "worker exited with {status}: {}",
            String::from_utf8_lossy(&errors)
        );
    }
    let response: std::result::Result<T, String> =
        serde_json::from_slice(&output).context("invalid worker response")?;
    response.map_err(|error| anyhow!(error))
}

pub fn supervise(
    command: &mut Command,
    input: &[u8],
    timeout: Duration,
) -> Result<(std::process::ExitStatus, Vec<u8>, Vec<u8>)> {
    supervise_cancel(command, input, timeout, None)
}

pub fn supervise_cancel(
    command: &mut Command,
    input: &[u8],
    timeout: Duration,
    cancel: Option<&std::sync::atomic::AtomicBool>,
) -> Result<(std::process::ExitStatus, Vec<u8>, Vec<u8>)> {
    if input.len() > MAX {
        bail!("worker request exceeds frame limit");
    }
    let deadline = Instant::now() + timeout;
    command.process_group(0);
    let owns_group = true;
    let mut child = Reap(
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .context("spawn worker")?,
        owns_group,
    );
    SPAWNS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let stdin = child.0.stdin.take().context("worker stdin")?;
    let mut stdout = child.0.stdout.take().context("worker stdout")?;
    let mut stderr = child.0.stderr.take().context("worker stderr")?;
    nonblocking(&stdin)?;
    nonblocking(&stdout)?;
    nonblocking(&stderr)?;
    let mut remaining = input;
    let mut stdin = Some(stdin);
    let (mut output, mut errors) = (Vec::new(), Vec::new());
    let (mut stdout_done, mut stderr_done) = (false, false);
    loop {
        if cancel.is_some_and(|cancel| cancel.load(std::sync::atomic::Ordering::Acquire)) {
            bail!("operation cancelled");
        }
        if Instant::now() >= deadline {
            bail!("worker exceeded {} second deadline", timeout.as_secs_f64());
        }
        if let Some(pipe) = &mut stdin {
            match pipe.write(remaining) {
                Ok(0) if !remaining.is_empty() => bail!("worker closed input early"),
                Ok(n) => remaining = &remaining[n..],
                Err(error)
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
                    ) => {},
                // The worker stopped reading, usually by exiting. Its status and stderr say why,
                // so stop writing and collect them below rather than report the broken pipe.
                Err(error) if error.kind() == std::io::ErrorKind::BrokenPipe => {
                    stdin.take();
                },
                Err(error) => return Err(error).context("write worker request"),
            }
            if remaining.is_empty() {
                stdin.take();
            }
        }
        if !stdout_done {
            stdout_done = drain(&mut stdout, &mut output)?;
        }
        if !stderr_done {
            stderr_done = drain(&mut stderr, &mut errors)?;
        }
        if let Some(status) = child.0.try_wait().context("wait for worker")?
            && stdout_done
            && stderr_done
        {
            if !remaining.is_empty() {
                bail!(
                    "worker exited with {status} before reading its request: {}",
                    String::from_utf8_lossy(&errors)
                );
            }
            return Ok((status, output, errors));
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[cfg(test)]
#[path = "unit/worker.rs"]
mod tests;
