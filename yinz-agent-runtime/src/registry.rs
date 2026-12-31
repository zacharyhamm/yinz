//! Leased pane registrations shared by provider-specific conversation routers.
use serde::{de::DeserializeOwned, Serialize};
use std::collections::HashMap;
use std::fs::{File, OpenOptions, TryLockError};
use std::io::{self, Read};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::SystemTime;
use yinz_errors::prelude::*;

pub struct Registration {
    pub dir: tempfile::TempDir,
    pub env: HashMap<String, String>,
    _lease: File,
}

impl Registration {
    /// Register a pane under `root`, routing reports to the sessions under `socket_dir` (the
    /// local socket dir, including its contract suffix).
    pub fn new(
        root: &Path,
        prefix: &str,
        mut env: HashMap<String, String>,
        socket_dir: &Path,
        ensure_secure_dir: fn(&Path) -> Result<()>,
    ) -> Result<Self> {
        let sockets = std::path::absolute(socket_dir).context("resolve pane socket directory")?;
        // YINZ_SOCKET_DIR takes the base; the socket dir appends the contract version.
        env.insert(
            yinz_types::envs::SOCKET_DIR_ENV_KEY.into(),
            sockets
                .parent()
                .and_then(Path::to_str)
                .context("encode pane socket directory")?
                .into(),
        );
        ensure_secure_dir(root).context("protect pane registry")?;
        let dir = tempfile::Builder::new()
            .prefix(prefix)
            .tempdir_in(root)
            .context("create pane registration")?;
        let lease = File::create(dir.path().join("lease")).context("create pane lease")?;
        lease.lock().context("hold pane lease")?;
        Ok(Self {
            dir,
            env,
            _lease: lease,
        })
    }
}

pub fn write_json(path: &Path, value: &impl Serialize) -> Result<()> {
    let mut file =
        tempfile::NamedTempFile::new_in(path.parent().context("missing registry directory")?)
            .context("prepare registry file")?;
    serde_json::to_writer(&mut file, value).context("write registry file")?;
    file.persist(path).context("publish registry file")?;
    Ok(())
}

/// A missing registry stays empty for this hook, even if another process creates it later.
pub struct Reader<'a> {
    root: Option<&'a Path>,
    uid: u32,
}

impl<'a> Reader<'a> {
    pub fn for_hook(
        root: &'a Path,
        agent: &crate::AgentEnvironment,
        trace: &std::sync::Mutex<crate::report::ReportTrace>,
    ) -> Option<Self> {
        // SAFETY: geteuid has no preconditions.
        let uid = unsafe { libc::geteuid() };
        match Self::open(root, agent.ensure_secure_dir, uid) {
            Ok(reader) => Some(reader),
            Err(_) => {
                if let Ok(trace) = trace.lock() {
                    trace.record("registry", trace.started.elapsed(), "refused");
                }
                None
            },
        }
    }

    pub fn open(
        root: &'a Path,
        ensure_secure_dir: fn(&Path) -> Result<()>,
        uid: u32,
    ) -> Result<Self> {
        // The writer's secure-dir check creates missing paths. Never ask it to follow a link.
        match root.symlink_metadata() {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Self { root: None, uid }),
            Err(e) => return Err(e).context("inspect pane registry"),
            Ok(meta) if !meta.is_dir() => bail!("pane registry is not a directory"),
            Ok(_) => ensure_secure_dir(root).context("protect pane registry")?,
        }
        Ok(Self {
            root: Some(root),
            uid,
        })
    }

    pub fn live_entries(&self) -> Result<impl Iterator<Item = PathBuf> + '_> {
        let entries = match self.root.map(std::fs::read_dir).transpose() {
            Ok(entries) => entries,
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(e).context("read pane registry"),
        };
        // The root may just have been tightened. Check each entry independently and skip
        // registrations that disappear while a hook is running.
        Ok(entries.into_iter().flatten().filter_map(|entry| {
            let entry = entry.ok()?;
            let meta = entry.metadata().ok()?;
            let dir = entry.path();
            (meta.is_dir() && meta.uid() == self.uid && self.lease_held(&dir).unwrap_or(false))
                .then_some(dir)
        }))
    }

    pub fn open_file(&self, path: &Path) -> io::Result<File> {
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)?;
        let meta = file.metadata()?;
        if !meta.is_file() || meta.uid() != self.uid {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "untrusted pane registration file",
            ));
        }
        Ok(file)
    }

    fn lease_held(&self, dir: &Path) -> Result<bool> {
        let lease = self
            .open_file(&dir.join("lease"))
            .context("open pane lease")?;
        // Shared, so concurrent probes of a dead lease cannot see each other as its holder.
        match lease.try_lock_shared() {
            Ok(()) => Ok(false),
            Err(TryLockError::WouldBlock) => Ok(true),
            Err(TryLockError::Error(e)) => Err(e).context("check pane lease"),
        }
    }

    pub fn read_binding<T: DeserializeOwned>(&self, dir: &Path) -> Result<Option<(T, SystemTime)>> {
        let file = match self.open_file(&dir.join("binding.json")) {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e).context("open pane binding"),
        };
        let metadata = file.metadata().context("inspect pane binding")?;
        if metadata.len() > 16 * 1024 {
            return Ok(None);
        }
        let binding = serde_json::from_reader(file.take(16 * 1024)).context("read pane binding")?;
        let modified = metadata.modified().context("read pane binding time")?;
        Ok(Some((binding, modified)))
    }

    pub fn latest_binding<T: DeserializeOwned>(
        &self,
        matches: impl Fn(&T) -> bool,
    ) -> Result<Option<T>> {
        // shortcut: scan open registrations, index by session if thousands of panes make this hot.
        let mut latest = None;
        for dir in self
            .live_entries()
            .context("list live pane registrations")?
        {
            if let Ok(Some((binding, modified))) = self.read_binding(&dir)
                && matches(&binding)
                && latest.as_ref().is_none_or(|(time, _)| modified > *time)
            {
                latest = Some((modified, binding));
            }
        }
        Ok(latest.map(|(_, binding)| binding))
    }
}

#[cfg(test)]
#[path = "unit/agent_registry_tests.rs"]
mod tests;
