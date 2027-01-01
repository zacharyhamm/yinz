//! The sockets on which running apps wait for a window, in a directory of their own.
//!
//! A socket is named after its pane. Binding, and removing what an ended app left, both hold a
//! lock on the directory. So a socket that refuses a connection under the lock is stale.
use anyhow::{bail, ensure, Context};
use smithay::reexports::rustix::{
    fs::OFlags,
    io::Errno,
    net::{
        accept_with, bind, connect as connect_to, listen, socket_with, AddressFamily,
        SocketAddrUnix, SocketFlags, SocketType,
    },
    process::geteuid,
};
use std::{
    fs::{DirBuilder, File, OpenOptions, Permissions, TryLockError},
    io::ErrorKind,
    os::{
        fd::{AsFd, BorrowedFd, OwnedFd},
        unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    },
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

/// How long to wait for the directory's lock. Every holder needs only a few system calls.
const LOCK_LIMIT: Duration = Duration::from_secs(1);
/// Connections that can wait at once.
const BACKLOG: i32 = 16;

/// Whether `name` is the whole reference of a pane, which is also the name of its app's socket.
pub(crate) fn is_reference(name: &str) -> bool {
    name.len() == 12 && name.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// The directory with the sockets of running apps. It is open only while it is in use, because
/// a directory that is open does not tell anyone that it was deleted.
pub(crate) struct Directory {
    path: PathBuf,
}

impl Directory {
    /// Open the directory, and create it if it is missing. No other user can look into it.
    pub(crate) fn open(path: &Path) -> anyhow::Result<Self> {
        match DirBuilder::new().mode(0o700).create(path) {
            Err(error) if error.kind() != ErrorKind::AlreadyExists => {
                return Err(error).with_context(|| format!("create {}", path.display()));
            },
            _ => {},
        }
        let directory = Self {
            path: path.to_owned(),
        };
        let opened = directory.file()?;
        let metadata = opened
            .metadata()
            .with_context(|| format!("examine {}", path.display()))?;
        ensure!(
            metadata.uid() == geteuid().as_raw(),
            "{} belongs to another user",
            path.display()
        );
        if metadata.mode() & 0o777 != 0o700 {
            opened
                .set_permissions(Permissions::from_mode(0o700))
                .with_context(|| format!("make {} private", path.display()))?;
        }
        Ok(directory)
    }

    fn file(&self) -> anyhow::Result<File> {
        OpenOptions::new()
            .read(true)
            .custom_flags((OFlags::DIRECTORY | OFlags::NOFOLLOW).bits() as i32)
            .open(&self.path)
            .with_context(|| format!("open {}", self.path.display()))
    }

    /// Hold the lock for as long as the result lives.
    fn lock(&self) -> anyhow::Result<Lock> {
        let file = self.file()?;
        let limit = Instant::now() + LOCK_LIMIT;
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(Lock(file)),
                Err(TryLockError::WouldBlock) if Instant::now() < limit => {
                    std::thread::park_timeout(Duration::from_millis(5));
                },
                Err(error) => {
                    return Err(error).with_context(|| format!("lock {}", self.path.display()));
                },
            }
        }
    }

    /// Connect to the app in `pane`. None if there is none, and a socket that an ended app left
    /// is removed.
    pub(crate) fn connect(&self, pane: &str) -> anyhow::Result<Option<OwnedFd>> {
        let path = self.path.join(pane);
        match connect(&path)? {
            Answer::Connected(socket) => return Ok(Some(socket)),
            Answer::Missing => return Ok(None),
            // An app that is about to listen also refuses, but it holds the lock.
            Answer::Refused => {},
        }
        let _lock = self.lock()?;
        match connect(&path)? {
            Answer::Connected(socket) => Ok(Some(socket)),
            Answer::Missing => Ok(None),
            Answer::Refused => {
                remove(&path)?;
                Ok(None)
            },
        }
    }

    /// Remove every socket that an ended app left.
    pub(crate) fn sweep(&self) -> anyhow::Result<()> {
        let entries = self
            .path
            .read_dir()
            .with_context(|| format!("list {}", self.path.display()))?;
        for entry in entries {
            let name = entry
                .with_context(|| format!("list {}", self.path.display()))?
                .file_name();
            // Nothing else belongs to an app, and a failure concerns only one of them.
            if let Some(name) = name.to_str()
                && is_reference(name)
                && let Err(error) = self.connect(name)
            {
                log::debug!("could not check the app in pane {name}: {error:#}");
            }
        }
        Ok(())
    }

    /// Wait for windows at the socket of `pane`. Fails if another running app has it.
    pub(crate) fn listen(self, pane: &str) -> anyhow::Result<Listener> {
        ensure!(is_reference(pane), "{pane:?} is not a pane");
        let path = self.path.join(pane);
        let socket = new_socket()?;
        let lock = self.lock()?;
        let address = address(&path)?;
        match bind(&socket, &address) {
            Err(Errno::ADDRINUSE) => {
                match connect(&path)? {
                    Answer::Connected(_) => bail!("another app is running in pane {pane}"),
                    Answer::Refused => remove(&path)?,
                    Answer::Missing => {},
                }
                bind(&socket, &address)
            },
            result => result,
        }
        .with_context(|| format!("create {}", path.display()))?;
        listen(&socket, BACKLOG).with_context(|| format!("listen on {}", path.display()))?;
        let identity = identity(&path)?;
        drop(lock);
        Ok(Listener {
            directory: self,
            path,
            identity,
            socket,
        })
    }
}

/// The lock on a directory.
struct Lock(File);

impl Drop for Lock {
    fn drop(&mut self) {
        // Closing the file would not release a lock that a process started meanwhile inherited.
        if let Err(error) = self.0.unlock() {
            log::warn!("could not unlock the directory of app sockets: {error}");
        }
    }
}

/// Where an app waits for a window. Dropping it removes the socket.
pub(crate) struct Listener {
    directory: Directory,
    path: PathBuf,
    /// Which file the socket is. A new app in the pane can have another one at the same path.
    identity: (u64, u64),
    socket: OwnedFd,
}

impl Listener {
    /// The next connection that waits, if there is one.
    pub(crate) fn accept(&self) -> Result<Option<OwnedFd>, Errno> {
        match accept_with(&self.socket, SocketFlags::CLOEXEC | SocketFlags::NONBLOCK) {
            Ok(socket) => Ok(Some(socket)),
            Err(Errno::WOULDBLOCK) => Ok(None),
            // The window gave up before its turn.
            Err(Errno::CONNABORTED) => Ok(None),
            Err(error) => Err(error),
        }
    }

    fn remove(&self) -> anyhow::Result<()> {
        let _lock = self.directory.lock()?;
        match identity(&self.path) {
            Ok(identity) if identity == self.identity => remove(&self.path),
            // Someone else removed or replaced it.
            _ => Ok(()),
        }
    }
}

impl AsFd for Listener {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.socket.as_fd()
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        // A later app or window removes what is left.
        if let Err(error) = self.remove() {
            log::warn!("could not remove the app's socket: {error:#}");
        }
    }
}

enum Answer {
    Connected(OwnedFd),
    Refused,
    Missing,
}

/// Connect without waiting.
fn connect(path: &Path) -> anyhow::Result<Answer> {
    let socket = new_socket()?;
    match connect_to(&socket, &address(path)?) {
        Ok(()) => Ok(Answer::Connected(socket)),
        Err(Errno::CONNREFUSED) => Ok(Answer::Refused),
        Err(Errno::NOENT) => Ok(Answer::Missing),
        // A full backlog, or something that is not an app's socket.
        Err(error) => Err(error).with_context(|| format!("connect to {}", path.display())),
    }
}

fn new_socket() -> anyhow::Result<OwnedFd> {
    socket_with(
        AddressFamily::UNIX,
        SocketType::SEQPACKET,
        SocketFlags::CLOEXEC | SocketFlags::NONBLOCK,
        None,
    )
    .context("create a socket")
}

fn address(path: &Path) -> anyhow::Result<SocketAddrUnix> {
    SocketAddrUnix::new(path).with_context(|| format!("use {} as a socket", path.display()))
}

fn identity(path: &Path) -> anyhow::Result<(u64, u64)> {
    let metadata = path
        .symlink_metadata()
        .with_context(|| format!("examine {}", path.display()))?;
    Ok((metadata.dev(), metadata.ino()))
}

fn remove(path: &Path) -> anyhow::Result<()> {
    match std::fs::remove_file(path) {
        Err(error) if error.kind() != ErrorKind::NotFound => {
            Err(error).with_context(|| format!("remove {}", path.display()))
        },
        _ => Ok(()),
    }
}

#[cfg(test)]
#[path = "unit/socket.rs"]
mod tests;
