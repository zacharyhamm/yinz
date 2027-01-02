//! The sockets on which running apps wait for a window, in a directory of their own.
//!
//! A socket is named after its pane. Binding, and removing what an ended app left, both hold a
//! lock on the directory. So a socket that refuses a connection under the lock is stale.
//!
//! The socket of an app outside any pane is named after the app. Its record and the socket of its
//! display are beside it. They come together, under the lock. The sockets go when the app ends. The
//! record stays if the session can still have a pane for the app. A window of that session closes the
//! pane, and then removes the record with [`Directory::forget`].
use crate::record::{AppId, Owner, Record};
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
    cell::Cell,
    collections::BTreeSet,
    fs::{DirBuilder, File, OpenOptions, Permissions, TryLockError},
    io::{ErrorKind, Write},
    os::{
        fd::{AsFd, BorrowedFd, OwnedFd},
        unix::{
            fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
            net::UnixListener,
        },
    },
    path::{Path, PathBuf},
    rc::Rc,
    time::{Duration, Instant},
};

/// How long to wait for the directory's lock. Every holder needs only a few system calls.
const LOCK_LIMIT: Duration = Duration::from_secs(1);
/// Connections that can wait at once.
const BACKLOG: i32 = 16;
/// A record that is being written. Only the holder of the lock has one.
const UNFINISHED_RECORD: &str = ".record";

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

    /// Connect to the app in a pane, or to the one with this ID. None if there is none, and the
    /// sockets that an ended app left are removed.
    pub(crate) fn connect(&self, name: &str) -> anyhow::Result<Option<OwnedFd>> {
        let path = self.path.join(name);
        let others = self.beside(name);
        match connect(&path)? {
            Answer::Connected(socket) => return Ok(Some(socket)),
            Answer::Missing if others.iter().all(|file| !file.exists()) => return Ok(None),
            // An app that is about to listen also refuses, but it holds the lock.
            Answer::Missing | Answer::Refused => {},
        }
        let _lock = self.lock()?;
        if let Answer::Connected(socket) = connect(&path)? {
            return Ok(Some(socket));
        }
        remove_all(others.iter().chain([&path]))?;
        Ok(None)
    }

    /// The other socket that an app has beside its own.
    fn beside(&self, name: &str) -> Vec<PathBuf> {
        AppId::parse(name).map_or_else(Vec::new, |app| vec![self.path.join(app.display())])
    }

    /// The names of the files in the directory.
    fn files(&self) -> anyhow::Result<Vec<String>> {
        let list = || format!("list {}", self.path.display());
        let mut files = Vec::new();
        for entry in self.path.read_dir().with_context(list)? {
            // No app has a file with any other name.
            files.extend(entry.with_context(list)?.file_name().into_string());
        }
        Ok(files)
    }

    /// Remove the record of an app that has ended and has no pane any more.
    pub(crate) fn forget(&self, app: &AppId) -> anyhow::Result<()> {
        ensure!(
            self.connect(app.as_str())?.is_none(),
            "the app {app} still runs"
        );
        let _lock = self.lock()?;
        remove(&self.path.join(app.record()))
    }

    /// Remove the sockets that ended apps left.
    pub(crate) fn sweep(&self) -> anyhow::Result<()> {
        let files = self.files()?;
        let apps: BTreeSet<_> = files
            .iter()
            .filter_map(|file| match AppId::of_file(file) {
                Some(app) => Some(app.to_string()),
                None => is_reference(file).then(|| file.clone()),
            })
            .collect();
        for app in apps {
            // A failure concerns only one of them.
            if let Err(error) = self.connect(&app) {
                log::debug!("could not check the app {app}: {error:#}");
            }
        }
        if files.iter().any(|file| file == UNFINISHED_RECORD) {
            let _lock = self.lock()?;
            remove(&self.path.join(UNFINISHED_RECORD))?;
        }
        Ok(())
    }

    /// The record of an app that runs outside any pane. None if there is none.
    pub(crate) fn record(&self, app: &AppId) -> anyhow::Result<Option<Record>> {
        let path = self.path.join(app.record());
        let bytes = match std::fs::read(&path) {
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            bytes => bytes.with_context(|| format!("read {}", path.display()))?,
        };
        let record: Record =
            serde_json::from_slice(&bytes).with_context(|| format!("read {}", path.display()))?;
        ensure!(
            record.app == *app,
            "{} is the record of another app",
            path.display()
        );
        Ok(Some(record))
    }

    /// The records of this session's apps. One can be of an app that has ended.
    pub(crate) fn records_of(&self, owner: &Owner) -> anyhow::Result<Vec<Record>> {
        let files = self.files()?;
        let records = files
            .iter()
            .filter_map(|file| self.record(&AppId::of_record(file)?).transpose());
        Ok(records
            // One that cannot be read hides only its own app.
            .filter_map(|record| {
                record
                    .inspect_err(|error| log::warn!("could not find an app: {error:#}"))
                    .ok()
            })
            .filter(|record| record.owner == *owner)
            .collect())
    }

    /// Give the apps of one session to another, such as when the session has a new name.
    pub(crate) fn hand_over(&self, from: &Owner, to: &Owner) -> anyhow::Result<()> {
        let _lock = self.lock()?;
        for record in self.records_of(from)? {
            self.write(&Record {
                owner: to.clone(),
                ..record
            })?;
        }
        Ok(())
    }

    /// Write a record at once, so that nobody reads a part of it. The caller holds the lock.
    fn write(&self, record: &Record) -> anyhow::Result<()> {
        let unfinished = self.path.join(UNFINISHED_RECORD);
        let bytes = serde_json::to_vec(record).context("describe an app")?;
        // One that a killed process left can have any contents.
        remove(&unfinished)?;
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&unfinished)
            .and_then(|mut file| file.write_all(&bytes))
            .with_context(|| format!("write {}", unfinished.display()))?;
        let path = self.path.join(record.app.record());
        std::fs::rename(&unfinished, &path).with_context(|| format!("write {}", path.display()))
    }

    /// Wait for windows at the socket of an app outside any pane, and for the app itself at the
    /// other. All three are there, or none of them.
    pub(crate) fn host(self, record: &Record) -> anyhow::Result<(Listener, UnixListener, PathBuf)> {
        let path = self.path.join(record.app.as_str());
        let display = std::path::absolute(self.path.join(record.app.display()))
            .context("locate the display's socket")?;
        let others = self.beside(record.app.as_str());
        let kept = self.path.join(record.app.record());
        let lock = self.lock()?;
        let created = (|| {
            let (socket, identity) = create(&path)?;
            let listener = UnixListener::bind(&display)
                .with_context(|| format!("listen on {}", display.display()))?;
            self.write(record)?;
            Ok((socket, identity, listener))
        })();
        let (socket, identity, listener) = match created {
            Ok(created) => created,
            Err(error) => {
                // The ID is random, so nobody else has files with this name.
                if let Err(error) = remove_all(others.iter().chain([&path, &kept])) {
                    log::warn!("could not remove the sockets of a failed app: {error:#}");
                }
                return Err(error);
            },
        };
        drop(lock);
        let windows = Listener {
            directory: self,
            path,
            identity,
            socket,
            others,
            record: Some(kept),
            keeps_record: Rc::default(),
        };
        Ok((windows, listener, display))
    }

    /// Wait for windows at the socket of `pane`. Fails if another running app has it.
    pub(crate) fn listen(self, pane: &str) -> anyhow::Result<Listener> {
        ensure!(is_reference(pane), "{pane:?} is not a pane");
        let path = self.path.join(pane);
        let lock = self.lock()?;
        match connect(&path)? {
            Answer::Connected(_) => bail!("another app is running in pane {pane}"),
            Answer::Refused => remove(&path)?,
            Answer::Missing => {},
        }
        let (socket, identity) = create(&path)?;
        drop(lock);
        Ok(Listener {
            directory: self,
            path,
            identity,
            socket,
            others: Vec::new(),
            record: None,
            keeps_record: Rc::default(),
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
    /// What is removed together with the socket.
    others: Vec<PathBuf>,
    /// The record of an app outside any pane.
    record: Option<PathBuf>,
    /// The app's session can have a pane for it, so the record is not removed with the socket.
    keeps_record: Rc<Cell<bool>>,
}

impl Listener {
    /// Whether the app's record stays when the app ends. At first it does not.
    pub(crate) fn keeps_record(&self) -> Rc<Cell<bool>> {
        self.keeps_record.clone()
    }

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
            Ok(identity) if identity == self.identity => {
                let record = self.record.iter().filter(|_| !self.keeps_record.get());
                remove_all(self.others.iter().chain([&self.path]).chain(record))
            },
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

/// Create a socket that takes connections, and say which file it is.
fn create(path: &Path) -> anyhow::Result<(OwnedFd, (u64, u64))> {
    let socket = new_socket()?;
    bind(&socket, &address(path)?).with_context(|| format!("create {}", path.display()))?;
    listen(&socket, BACKLOG).with_context(|| format!("listen on {}", path.display()))?;
    Ok((socket, identity(path)?))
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

/// Remove these files in turn, even if one of them stays.
fn remove_all<'a>(paths: impl Iterator<Item = &'a PathBuf>) -> anyhow::Result<()> {
    let mut removed = Ok(());
    for path in paths {
        removed = removed.and(remove(path));
    }
    removed
}

#[cfg(test)]
#[path = "unit/socket.rs"]
mod tests;
