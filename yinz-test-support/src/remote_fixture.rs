//! Ownership and provenance for the single host-wide remote-test compose project.
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{self, Read},
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

pub const ALIAS: &str = "yinz-remote-pane";
const NONCE_FILE: &str = "/tmp/yinz-reviewed-fixture";
const GUEST_BINARY: &str = "/usr/src/yinz/remote-test/yinz";

pub struct Lease {
    _file: File,
}

impl Lease {
    pub fn acquire() -> Result<Self> {
        // TMPDIR can differ between nextest, the CLI and another worktree.
        Self::at(Path::new("/tmp/yinz-remote-pane-fixture.lock"))
    }

    fn at(path: &Path) -> Result<Self> {
        use std::os::unix::fs::OpenOptionsExt;
        let file = File::options()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .custom_flags(libc::O_NOFOLLOW)
            .mode(0o600)
            .open(path)
            .context("open remote fixture lease")?;
        file.try_lock()
            .context("another operation owns the remote fixture")?;
        Ok(Self { _file: file })
    }
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Identity {
    worktree: PathBuf,
    commit: String,
    nonce: uuid::Uuid,
    executable: String,
}

fn output(command: &mut Command) -> Result<String> {
    let output = command.output().context("run fixture identity check")?;
    ensure!(
        output.status.success(),
        "fixture identity check failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8(output.stdout)
        .context("decode fixture identity")?
        .trim()
        .to_owned())
}

pub fn clean_head(root: &Path) -> Result<Option<String>> {
    let git = || {
        let mut git = Command::new("git");
        git.current_dir(root);
        git
    };
    if !output(git().args(["status", "--porcelain=v1", "--untracked-files=normal"]))?.is_empty() {
        return Ok(None);
    }
    Ok(Some(output(git().args(["rev-parse", "--verify", "HEAD"]))?))
}

fn digest(path: &Path) -> Result<String> {
    let mut file = File::open(path).context("open served fixture executable")?;
    let mut hash = Sha256::new();
    let mut buf = [0; 65536];
    loop {
        let count = file.read(&mut buf).context("read fixture executable")?;
        if count == 0 {
            break;
        }
        hash.update(&buf[..count]);
    }
    Ok(hash
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

fn remote(root: &Path, script: &str) -> Result<String> {
    let mut command = Command::new(root.join("target/remote-test/bin/ssh"));
    command.args([
        "-o",
        "BatchMode=yes",
        "-o",
        "ConnectTimeout=5",
        "-o",
        "ServerAliveInterval=3",
        "-o",
        "ServerAliveCountMax=2",
        "--",
        ALIAS,
        script,
    ]);
    // A connected SSH peer can keep sending keepalives while its command stalls.
    let output = bounded_output(&mut command, Duration::from_secs(15))?;
    ensure!(
        output.status.success(),
        "fixture SSH check failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8(output.stdout)
        .context("decode fixture SSH output")?
        .trim()
        .into())
}

fn bounded_output(command: &mut Command, timeout: Duration) -> Result<std::process::Output> {
    use std::process::Stdio;
    use std::time::Instant;
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("start fixture SSH check")?;
    let end = Instant::now() + timeout;
    loop {
        if child
            .try_wait()
            .context("poll fixture SSH check")?
            .is_some()
        {
            return child.wait_with_output().context("read fixture SSH check");
        }
        if Instant::now() >= end {
            let _ = child.kill();
            child.wait().context("reap expired fixture SSH check")?;
            anyhow::bail!("fixture SSH identity check exceeded {timeout:?}");
        }
        std::thread::park_timeout(Duration::from_millis(20));
    }
}

impl Identity {
    fn receipt(root: &Path) -> PathBuf {
        root.join("target/remote-test/reviewed.json")
    }

    pub fn invalidate(root: &Path, _lease: &Lease) -> Result<()> {
        match fs::remove_file(Self::receipt(root)) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            result => result.context("invalidate fixture readiness"),
        }
    }

    pub fn publish(root: &Path, original: Option<String>, lease: &Lease) -> Result<()> {
        let Some(commit) = original else {
            return Ok(());
        };
        ensure!(
            clean_head(root)?.as_ref() == Some(&commit),
            "worktree changed during fixture setup"
        );
        let identity = Self {
            commit,
            worktree: root.canonicalize().context("resolve fixture worktree")?,
            nonce: uuid::Uuid::new_v4(),
            executable: digest(&root.join("target/remote-test/yinz"))?,
        };
        remote(
            root,
            &format!(
                "umask 077 && printf '%s\\n' {} > {NONCE_FILE}",
                identity.nonce
            ),
        )?;
        identity.attest(root, lease)?;
        let bytes = serde_json::to_vec(&identity).context("serialize fixture readiness")?;
        fs::write(Self::receipt(root), bytes).context("publish fixture readiness")
    }

    pub fn read(root: &Path, lease: &Lease) -> Result<Self> {
        let receipt = fs::read(Self::receipt(root))
            .context("build the SSH fixture from a clean worktree first")?;
        let identity: Self = serde_json::from_slice(&receipt).context("read fixture readiness")?;
        identity.attest(root, lease)?;
        Ok(identity)
    }

    fn matches(&self, worktree: &Path, commit: Option<&str>, guest: &str) -> Result<()> {
        ensure!(
            self.worktree == worktree && Some(self.commit.as_str()) == commit,
            "fixture worktree or commit mismatch"
        );
        let expected = format!("{}\n{}", self.nonce, self.executable);
        ensure!(
            guest == expected,
            "served fixture nonce or executable digest mismatch"
        );
        Ok(())
    }

    pub fn attest(&self, root: &Path, _lease: &Lease) -> Result<()> {
        let guest = remote(root, &format!("set -e; test \"$(command -v yinz)\" = /usr/local/bin/yinz; grep -Fx 'exec \"{GUEST_BINARY}\" \"$@\"' /usr/local/bin/yinz >/dev/null; cat {NONCE_FILE}; sha256sum {GUEST_BINARY} | cut -d' ' -f1"))?;
        self.matches(
            &root.canonicalize().context("resolve tested worktree")?,
            clean_head(root)?.as_deref(),
            &guest,
        )
    }
}

#[cfg(test)]
#[path = "unit/remote_fixture.rs"]
mod tests;
