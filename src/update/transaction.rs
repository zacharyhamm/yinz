//! A recoverable installation, independent of the session migration coordinator.
//!
//! Publication exchanges complete trees and keeps the displaced generation. The
//! journal records intent before each transition; inode identities distinguish a
//! completed rename from a crash just before it. Binary and data-directory claims
//! survive participant helper exits. Drop only releases advisory process locks.
use serde::Serialize;
use std::{
    ffi::CString,
    fs::{self, File, OpenOptions},
    io::Write,
    os::unix::{ffi::OsStrExt, fs::OpenOptionsExt, fs::PermissionsExt},
    path::{Path, PathBuf},
};
use yinz_runtime::errors::prelude::*;

use yinz_runtime::install_transaction::{
    identity, missing_journal, sidecar, Claim, Identity, Journal, CLAIM_NAME, JOURNAL_SUFFIX,
};
pub(crate) use yinz_runtime::install_transaction::{read_json, Status};

struct Location {
    executable: PathBuf,
    plugins: PathBuf,
    journal: PathBuf,
    claim: PathBuf,
    _locks: [File; 3],
}

/// Live servers hold the builtin lock shared while they read installed plugin
/// sources (`yinz_runtime::builtin_generation::read_guard`). Those readers finish, so wait
/// briefly for them instead of reporting a concurrent update.
const SHARED_READER_WAIT: std::time::Duration = std::time::Duration::from_secs(30);

fn lock(path: &Path, wait: std::time::Duration) -> Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_CLOEXEC)
        .open(path)
        .with_context(|| format!("open installation lock {}", path.display()))?;
    lock_file(file, path, wait)
}

fn lock_directory(path: &Path, wait: std::time::Duration) -> Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_CLOEXEC | nix::libc::O_DIRECTORY)
        .open(path)
        .with_context(|| format!("open builtin directory lock {}", path.display()))?;
    lock_file(file, path, wait)
}

fn lock_file(file: File, path: &Path, wait: std::time::Duration) -> Result<File> {
    let deadline = std::time::Instant::now() + wait;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(std::fs::TryLockError::WouldBlock) if std::time::Instant::now() < deadline => {
                std::thread::park_timeout(std::time::Duration::from_millis(50));
            },
            Err(error) => {
                return Err(anyhow!("{error}")).with_context(|| {
                    format!(
                        "installation is busy ({}); another update or plugin load is running",
                        path.display()
                    )
                })
            },
        }
    }
}

impl Location {
    fn lock(executable: &Path, data_dir: &Path) -> Result<Self> {
        let executable = executable
            .canonicalize()
            .context("resolve installed executable")?;
        anyhow::ensure!(executable.is_file(), "installed executable is not a file");
        for path in [
            data_dir.to_path_buf(),
            data_dir.join("plugins"),
            data_dir.join("plugins/builtins"),
        ] {
            anyhow::ensure!(
                !path.is_symlink(),
                "builtin installation directory is a symlink: {}",
                path.display()
            );
        }
        fs::create_dir_all(data_dir.join("plugins")).context("create builtin parent directory")?;
        let plugins = data_dir
            .join("plugins")
            .canonicalize()
            .context("resolve builtin parent directory")?;
        let binary_lock = lock(
            &sidecar(&executable, ".yinz-update.lock")?,
            std::time::Duration::ZERO,
        )?;
        let data_lock = lock(&plugins.join(".yinz-update.lock"), SHARED_READER_WAIT)?;
        // Retain the sidecar for older updaters/readers, and synchronize new
        // readers on the directory they can open without write permissions.
        let directory_lock = lock_directory(&plugins, SHARED_READER_WAIT)?;
        Ok(Self {
            journal: sidecar(&executable, JOURNAL_SUFFIX)?,
            claim: plugins.join(CLAIM_NAME),
            executable,
            plugins,
            _locks: [binary_lock, data_lock, directory_lock],
        })
    }

    fn read_journal(&self) -> Result<Option<Journal>> {
        let Some(journal) = read_json::<Journal>(&self.journal)? else {
            return Ok(None);
        };
        anyhow::ensure!(
            journal.format == 1,
            "unsupported installation journal format"
        );
        anyhow::ensure!(
            journal.executable == self.executable,
            "unfinished update belongs to another binary or data directory: {}",
            self.journal.display()
        );
        if journal.plugins != self.plugins {
            let old_claim = read_json::<Claim>(&journal.plugins.join(CLAIM_NAME))?;
            anyhow::ensure!(journal.status.terminal()
                && !journal.binary_root.exists() && !journal.data_root.exists()
                && old_claim.is_none_or(|claim| claim.operation != journal.operation || claim.executable != journal.executable),
                "unfinished update belongs to data directory {}; recover it before using another data directory", journal.plugins.display());
        }
        journal.verify_artifact_paths()?;
        Ok(Some(journal))
    }

    fn check_claim(&self, operation: &str) -> Result<()> {
        if let Some(claim) = read_json::<Claim>(&self.claim)? {
            anyhow::ensure!(
                claim.operation == operation && claim.executable == self.executable,
                "builtin installation belongs to unfinished update {} for {}",
                claim.operation,
                claim.executable.display()
            );
        }
        Ok(())
    }

    fn claim(&self, operation: &str) -> Result<()> {
        self.check_claim(operation)?;
        write_json(
            &self.claim,
            &Claim {
                operation: operation.to_owned(),
                executable: self.executable.clone(),
            },
        )
    }
}

/// Persistent installation state; dropping it deliberately does not roll back.
pub(crate) struct Transaction {
    location: Location,
    journal: Journal,
}

impl Transaction {
    pub(crate) fn prepare(
        source: &Path,
        executable: &Path,
        data_dir: &Path,
        operation: &str,
    ) -> Result<Self> {
        anyhow::ensure!(
            !operation.is_empty()
                && operation.len() <= 256
                && !operation.chars().any(char::is_control),
            "invalid update operation ID"
        );
        anyhow::ensure!(
            source.join("yinz").is_file()
                && !source.join("yinz").is_symlink()
                && source.join("plugins/builtins").is_dir(),
            "release is missing its executable or builtin plugins"
        );
        let location = Location::lock(executable, data_dir)?;
        if let Some(journal) = location.read_journal()? {
            if journal.operation == operation {
                location.check_claim(operation)?;
                anyhow::ensure!(matches!(journal.status, Status::Prepared | Status::Publishing | Status::Published | Status::Committed), "update preparation was interrupted or rolled back; recover operation {operation} before retrying");
                return Ok(Self { location, journal });
            }
            anyhow::ensure!(
                journal.status.terminal(),
                "installation belongs to unfinished update {}",
                journal.operation
            );
            // A terminal operation whose cleanup failed may still hold its claim.
            // Cleanup releases that claim before the new operation checks it.
            let mut previous = Self { location, journal };
            previous.cleanup()?;
            previous.location.check_claim(operation)?;
            return Self::prepare_after_lock(source, previous.location, operation);
        }
        location.check_claim(operation)?;
        Self::prepare_after_lock(source, location, operation)
    }

    fn prepare_after_lock(source: &Path, location: Location, operation: &str) -> Result<Self> {
        // Both parents are probed before recording any publication intent. In
        // particular, an unsupported atomic directory exchange cannot leave a
        // partially replaced builtin tree.
        let binary_parent = location
            .executable
            .parent()
            .context("executable has no parent")?;
        probe_exchange(binary_parent)?;
        probe_exchange(&location.plugins)?;
        let binary_root = tempfile::Builder::new()
            .prefix(".yinz-update-")
            .tempdir_in(binary_parent)
            .context("stage executable beside installation")?;
        let data_root = tempfile::Builder::new()
            .prefix(".yinz-update-")
            .tempdir_in(&location.plugins)
            .context("stage builtin generation beside installation")?;
        let journal = Journal {
            format: 1,
            operation: operation.to_owned(),
            executable: location.executable.clone(),
            plugins: location.plugins.clone(),
            status: Status::Staging,
            binary_root: binary_root.path().to_path_buf(),
            binary_root_id: identity(binary_root.path())?
                .context("missing binary staging directory")?,
            data_root: data_root.path().to_path_buf(),
            data_root_id: identity(data_root.path())?
                .context("missing builtin staging directory")?,
            old_binary: identity(&location.executable)?.context("missing installed executable")?,
            old_builtins: identity(&location.plugins.join("builtins"))?,
            new_binary: None,
            new_builtins: None,
        };
        // Keep these paths even when the initial journal rename succeeds but its
        // directory fsync fails. Dropping TempDir on that error would strand an
        // observable Staging journal without the roots needed for recovery.
        let _ = binary_root.into_path();
        let _ = data_root.into_path();
        let mut transaction = Self { location, journal };
        let result = write_json(&transaction.location.journal, &transaction.journal)
            .and_then(|()| transaction.location.claim(operation))
            .and_then(|()| transaction.stage(source));
        if let Err(error) = result {
            return match transaction.rollback() {
                Ok(()) => {
                    Err(error.context("prepare installation; active generation was not changed"))
                },
                Err(recovery) => Err(error.context(format!(
                    "prepare installation; cleanup requires recovery of {operation}: {recovery:#}"
                ))),
            };
        }
        Ok(transaction)
    }

    fn stage(&mut self, source: &Path) -> Result<()> {
        fs::copy(source.join("yinz"), self.binary()).context("stage executable")?;
        fs::set_permissions(self.binary(), fs::Permissions::from_mode(0o755))
            .context("set staged executable permissions")?;
        File::open(self.binary())
            .context("open staged executable")?
            .sync_all()
            .context("sync staged executable")?;
        let generation = self.generation();
        let mut directory_modes = std::collections::BTreeMap::new();
        if self.journal.old_builtins.is_some() {
            copy_tree(&self.location.plugins.join("builtins"), &generation)?;
            collect_directory_modes(
                &self.location.plugins.join("builtins"),
                Path::new(""),
                &mut directory_modes,
            )?;
        }
        copy_tree(&source.join("plugins/builtins"), &generation)?;
        collect_directory_modes(
            &source.join("plugins/builtins"),
            Path::new(""),
            &mut directory_modes,
        )?;
        // Preserve custom directory privacy as well as file contents. Apply modes
        // only after staging so read-only installed directories can be overlaid.
        for (relative, permissions) in directory_modes.iter().rev() {
            fs::set_permissions(generation.join(relative), permissions.clone())
                .context("preserve builtin directory permissions")?;
        }
        sync_tree(&generation)?;
        sync_dir(&self.journal.binary_root)?;
        sync_dir(&self.journal.data_root)?;
        self.journal.new_binary = identity(&self.binary())?;
        self.journal.new_builtins = identity(&generation)?;
        self.set_status(Status::Prepared)
    }

    pub(crate) fn open(executable: &Path, data_dir: &Path, operation: &str) -> Result<Self> {
        Self::lookup(executable, data_dir, operation)?
            .context("no installation update journal for this operation")
    }

    /// The transaction that `operation` recorded here last, for a user who names it.
    pub(crate) fn recorded(executable: &Path, data_dir: &Path, operation: &str) -> Result<Self> {
        let location = Location::lock(executable, data_dir)?;
        let journal = location.read_journal()?.with_context(|| {
            format!(
                "{} has no record of update {operation}",
                location.executable.display()
            )
        })?;
        anyhow::ensure!(
            journal.operation == operation,
            "{} has moved on to update {}. Nothing of update {operation} is left to settle here",
            location.executable.display(),
            journal.operation
        );
        if !journal.status.terminal() {
            location.claim(operation)?;
        }
        Ok(Self { location, journal })
    }

    /// Absence means this operation currently has no matching journal. A different
    /// active operation is an error, never permission to roll its files back.
    pub(crate) fn lookup(
        executable: &Path,
        data_dir: &Path,
        operation: &str,
    ) -> Result<Option<Self>> {
        Self::lookup_for_rollback(executable, data_dir, operation, false, Ok)
    }

    /// Like [`Self::lookup`], but when `prepare_unconfirmed` (this operation's preparation
    /// never reported success), another operation's ownership also means absence. Preparation
    /// records this operation's journal before staging anything, and refuses to do so over
    /// another operation's active journal or data-directory claim. Without this operation's
    /// journal it can own nothing here, and the other operation's journal, claim and files are
    /// left exactly as they are.
    pub(crate) fn lookup_for_rollback<T>(
        executable: &Path,
        data_dir: &Path,
        operation: &str,
        prepare_unconfirmed: bool,
        // Keep the installation locks through the decision even on absence:
        // a Prepare inspecting a foreign journal must see the rollback receipt.
        finish: impl FnOnce(Option<Self>) -> Result<T>,
    ) -> Result<T> {
        let location = Location::lock(executable, data_dir)?;
        let Some(journal) = location.read_journal()? else {
            if !prepare_unconfirmed {
                location.check_claim(operation)?;
            }
            return finish(None);
        };
        if journal.operation != operation {
            if prepare_unconfirmed {
                return finish(None);
            }
            anyhow::ensure!(
                journal.status.terminal(),
                "installation journal belongs to operation {}",
                journal.operation
            );
            location.check_claim(operation)?;
            return finish(None);
        }
        if !journal.status.terminal() {
            location.claim(operation)?;
        }
        finish(Some(Self { location, journal }))
    }

    pub(crate) fn status(&self) -> Status {
        self.journal.status
    }

    pub(crate) fn publish(&mut self) -> Result<()> {
        if matches!(self.journal.status, Status::Published | Status::Committed) {
            anyhow::ensure!(
                identity(&self.location.executable)? == self.journal.new_binary
                    && identity(&self.location.plugins.join("builtins"))?
                        == self.journal.new_builtins,
                "published installation was modified"
            );
            return Ok(());
        }
        anyhow::ensure!(
            matches!(self.journal.status, Status::Prepared | Status::Publishing),
            "cannot publish installation in {:?}",
            self.journal.status
        );
        self.location.check_claim(&self.journal.operation)?;
        self.verify_roots()?;
        self.set_status(Status::Publishing)?;
        self.publish_builtins()?;
        self.publish_binary()?;
        self.set_status(Status::Published)
    }

    #[cfg(test)]
    pub(crate) fn publish_prefix_for_test(&mut self, exchanges: usize) -> Result<()> {
        assert!(exchanges <= 2);
        self.set_status(Status::Publishing)?;
        if exchanges >= 1 {
            self.publish_builtins()?;
        }
        if exchanges == 2 {
            self.publish_binary()?;
        }
        Ok(())
    }

    fn publish_builtins(&self) -> Result<()> {
        transition(
            &self.location.plugins.join("builtins"),
            &self.generation(),
            self.journal.old_builtins,
            self.journal
                .new_builtins
                .context("no staged builtin identity")?,
            true,
        )
    }

    fn publish_binary(&self) -> Result<()> {
        transition(
            &self.location.executable,
            &self.binary(),
            Some(self.journal.old_binary),
            self.journal
                .new_binary
                .context("no staged executable identity")?,
            true,
        )
    }

    pub(crate) fn rollback_participant(&mut self, prepare_unconfirmed: bool) -> Result<()> {
        // This executable keeps its terminal journal even after another executable
        // claims the shared builtins. A confirmed retry must check the current owner.
        if self.journal.status == Status::RolledBack && !prepare_unconfirmed {
            self.location.check_claim(&self.journal.operation)?;
        }
        self.rollback()
    }

    /// Whether this record proves that the installation never began to change.
    fn unpublished(&self) -> bool {
        matches!(self.journal.status, Status::Staging | Status::Prepared)
    }

    pub(crate) fn rollback(&mut self) -> Result<()> {
        anyhow::ensure!(
            self.journal.status != Status::Committed,
            "installation is already committed"
        );
        if self.journal.status == Status::RolledBack {
            return self.cleanup().map(|_| ());
        }
        self.location.check_claim(&self.journal.operation)?;
        self.verify_roots()?;
        // Publishing is recorded before the first exchange, so until then neither resource has
        // changed. Leave the installed files alone, even if someone has replaced them since.
        if !self.unpublished() {
            self.set_status(Status::RollingBack)?;
            if let Some(new) = self.journal.new_binary {
                transition(
                    &self.location.executable,
                    &self.binary(),
                    Some(self.journal.old_binary),
                    new,
                    false,
                )?;
            }
            if let Some(new) = self.journal.new_builtins {
                transition(
                    &self.location.plugins.join("builtins"),
                    &self.generation(),
                    self.journal.old_builtins,
                    new,
                    false,
                )?;
            }
        }
        self.set_status(Status::RolledBack)?;
        self.cleanup().map(|_| ())
    }

    pub(crate) fn commit(&mut self) -> Result<()> {
        anyhow::ensure!(
            matches!(self.journal.status, Status::Published | Status::Committed),
            "cannot commit installation in {:?}",
            self.journal.status
        );
        if self.journal.status != Status::Committed {
            anyhow::ensure!(
                identity(&self.location.executable)? == self.journal.new_binary
                    && identity(&self.location.plugins.join("builtins"))?
                        == self.journal.new_builtins,
                "published installation was modified before commit"
            );
            self.set_status(Status::Committed)?;
        }
        self.cleanup().map(|_| ())
    }

    #[cfg(test)]
    pub(crate) fn set_status_for_test(&mut self, status: Status) -> Result<()> {
        self.set_status(status)
    }

    #[cfg(test)]
    pub(crate) fn backup_roots_for_test(&self) -> (PathBuf, PathBuf) {
        (
            self.journal.binary_root.clone(),
            self.journal.data_root.clone(),
        )
    }

    pub(crate) fn binary(&self) -> PathBuf {
        self.journal.binary_root.join("binary")
    }
    fn generation(&self) -> PathBuf {
        self.journal.data_root.join("builtins")
    }

    fn set_status(&mut self, status: Status) -> Result<()> {
        let previous = self.journal.status;
        self.journal.status = status;
        if let Err(error) = write_json(&self.location.journal, &self.journal) {
            // Publication of the journal may itself have succeeded before a
            // directory-sync error. Never clean backups on the strength of an
            // in-memory terminal state that was not actually written.
            self.journal.status = previous;
            if let Ok(Some(observed)) = self.location.read_journal() {
                self.journal.status = observed.status;
            }
            return Err(error);
        }
        Ok(())
    }

    fn verify_roots(&self) -> Result<()> {
        for (path, expected) in [
            (&self.journal.binary_root, self.journal.binary_root_id),
            (&self.journal.data_root, self.journal.data_root_id),
        ] {
            anyhow::ensure!(
                identity(path)? == Some(expected),
                "staging directory changed: {}",
                path.display()
            );
        }
        Ok(())
    }

    /// Returns whether this attempt removed a staging directory or the claim.
    fn cleanup(&mut self) -> Result<bool> {
        anyhow::ensure!(
            self.journal.status.terminal(),
            "cannot remove an active installation generation"
        );
        // A prior helper may have observed the new receipt after rename but
        // failed its directory fsync. Make the terminal decision durable before
        // removing the only rollback copy, including on retry.
        write_json(&self.location.journal, &self.journal)?;
        let mut removed = false;
        for (path, expected) in [
            (&self.journal.binary_root, self.journal.binary_root_id),
            (&self.journal.data_root, self.journal.data_root_id),
        ] {
            if let Some(actual) = identity(path)? {
                anyhow::ensure!(
                    actual == expected,
                    "refusing to remove replaced staging directory: {}",
                    path.display()
                );
                make_retired_directories_writable(path)?;
                fs::remove_dir_all(path).context("remove retired installation generation")?;
                removed = true;
                sync_dir(path.parent().context("staging directory has no parent")?)?;
            }
        }
        if let Some(claim) = read_json::<Claim>(&self.location.claim)?
            && claim.operation == self.journal.operation
            && claim.executable == self.location.executable
        {
            fs::remove_file(&self.location.claim)
                .context("release persistent builtin installation claim")?;
            removed = true;
        }
        // On retry the claim or data generation may already be absent after
        // unlink succeeded but syncing its parent failed. The journal write
        // above likewise synced the parent of the binary generation.
        sync_dir(&self.location.plugins)?;
        // Keep a small terminal receipt so retried Commit/Rollback/Status requests
        // remain idempotent even after all generation backups have been removed.
        Ok(removed)
    }
}

fn transition(
    active: &Path,
    staged: &Path,
    old: Option<Identity>,
    new: Identity,
    publish: bool,
) -> Result<()> {
    let actual = identity(active)?;
    let desired = if publish { Some(new) } else { old };
    if actual == desired {
        // A previous helper may have completed rename but failed either parent
        // fsync. Repeating the observed transition must make it durable before
        // its caller records Published/RolledBack and may delete the backup.
        sync_dir(active.parent().context("installation has no parent")?)?;
        sync_dir(staged.parent().context("staging has no parent")?)?;
        return Ok(());
    }
    let expected = if publish { old } else { Some(new) };
    anyhow::ensure!(
        actual == expected,
        "installation ownership changed at {}; refusing recovery",
        active.display()
    );
    if old.is_some() {
        let staged_expected = if publish { Some(new) } else { old };
        anyhow::ensure!(
            identity(staged)? == staged_expected,
            "saved installation generation changed at {}",
            staged.display()
        );
        exchange(active, staged)?;
    } else if publish {
        anyhow::ensure!(
            identity(staged)? == Some(new),
            "staged builtin generation changed"
        );
        fs::rename(staged, active).context("publish initial builtin generation")?;
    } else {
        anyhow::ensure!(
            identity(staged)?.is_none(),
            "builtin recovery destination is occupied"
        );
        fs::rename(active, staged).context("withdraw initial builtin generation")?;
    }
    sync_dir(active.parent().context("installation has no parent")?)?;
    sync_dir(staged.parent().context("staging has no parent")?)
}

/// Directory permissions belong to the active generation; retained copies may
/// become writable only after a durable terminal decision permits their removal.
fn make_retired_directories_writable(path: &Path) -> Result<()> {
    let metadata = fs::symlink_metadata(path).context("inspect retired generation directory")?;
    if !metadata.is_dir() {
        return Ok(());
    }
    fs::set_permissions(
        path,
        fs::Permissions::from_mode(metadata.permissions().mode() | 0o700),
    )
    .context("permit cleanup of retired generation directory")?;
    for entry in fs::read_dir(path).context("read retired generation directory")? {
        let entry = entry.context("read retired generation entry")?;
        if entry
            .file_type()
            .context("inspect retired generation entry")?
            .is_dir()
        {
            make_retired_directories_writable(&entry.path())?;
        }
    }
    Ok(())
}

fn write_json(path: &Path, value: &impl Serialize) -> Result<()> {
    anyhow::ensure!(
        !path.is_symlink(),
        "update record is a symlink: {}",
        path.display()
    );
    let parent = path.parent().context("update record has no parent")?;
    let mut file = tempfile::NamedTempFile::new_in(parent).context("stage update record")?;
    serde_json::to_writer(&mut file, value).context("serialize update record")?;
    file.write_all(b"\n").context("finish update record")?;
    file.as_file().sync_all().context("sync update record")?;
    file.persist(path).context("publish update record")?;
    sync_dir(parent)
}

fn copy_tree(source: &Path, destination: &Path) -> Result<()> {
    anyhow::ensure!(
        !source.is_symlink() && source.is_dir(),
        "builtin source is not a regular directory: {}",
        source.display()
    );
    yinz_runtime::builtin_generation::copy_tree(source, destination)
        .context("stage complete builtin generation")
}

fn collect_directory_modes(
    source: &Path,
    relative: &Path,
    modes: &mut std::collections::BTreeMap<PathBuf, fs::Permissions>,
) -> Result<()> {
    let metadata = fs::symlink_metadata(source).context("inspect builtin directory permissions")?;
    anyhow::ensure!(
        metadata.is_dir(),
        "builtin source is not a regular directory"
    );
    modes
        .entry(relative.to_owned())
        .or_insert_with(|| metadata.permissions());
    for entry in fs::read_dir(source).context("read builtin directory permissions")? {
        let entry = entry.context("read builtin permission entry")?;
        if entry
            .file_type()
            .context("inspect builtin permission entry")?
            .is_dir()
        {
            collect_directory_modes(&entry.path(), &relative.join(entry.file_name()), modes)?;
        }
    }
    Ok(())
}

fn sync_tree(path: &Path) -> Result<()> {
    for entry in fs::read_dir(path).context("read staged builtin generation")? {
        let entry = entry.context("read staged builtin entry")?;
        if entry
            .file_type()
            .context("inspect staged builtin entry")?
            .is_dir()
        {
            sync_tree(&entry.path())?;
        } else {
            File::open(entry.path())
                .context("open staged builtin")?
                .sync_all()
                .context("sync staged builtin")?;
        }
    }
    sync_dir(path)
}

fn sync_dir(path: &Path) -> Result<()> {
    File::open(path)
        .with_context(|| format!("open directory {}", path.display()))?
        .sync_all()
        .with_context(|| format!("sync directory {}", path.display()))
}

fn probe_exchange(parent: &Path) -> Result<()> {
    let temp = tempfile::Builder::new()
        .prefix(".yinz-update-probe-")
        .tempdir_in(parent)
        .with_context(|| {
            format!(
                "installation directory is not writable: {}",
                parent.display()
            )
        })?;
    let left = temp.path().join("left");
    let right = temp.path().join("right");
    fs::create_dir(&left).context("create atomic exchange probe")?;
    fs::create_dir(&right).context("create atomic exchange probe")?;
    exchange(&left, &right)
        .context("installation filesystem does not support atomic generation exchange")
}

fn exchange(left: &Path, right: &Path) -> Result<()> {
    let left = CString::new(left.as_os_str().as_bytes()).context("invalid exchange path")?;
    let right = CString::new(right.as_os_str().as_bytes()).context("invalid exchange path")?;
    #[cfg(target_os = "linux")]
    // SAFETY: the C strings remain alive through the call and contain no NULs.
    let result = unsafe {
        nix::libc::renameat2(
            nix::libc::AT_FDCWD,
            left.as_ptr(),
            nix::libc::AT_FDCWD,
            right.as_ptr(),
            nix::libc::RENAME_EXCHANGE,
        )
    };
    #[cfg(target_os = "macos")]
    // SAFETY: the C strings remain alive through the call and contain no NULs.
    let result =
        unsafe { nix::libc::renamex_np(left.as_ptr(), right.as_ptr(), nix::libc::RENAME_SWAP) };
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    let result = {
        let _ = (left, right);
        anyhow::bail!("atomic installation exchange is unsupported on this platform");
    };
    if result == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error()).context("atomically exchange installation generations")
    }
}

/// Participant retries for the same operation are handled by its coordinator.
/// A different operation must recover the previous owner before staging.
pub(crate) fn recover_previous(
    paths: &yinz_runtime::RuntimePaths,
    executable: &Path,
    data_dir: &Path,
    operation: &str,
    check_cancellation: impl FnOnce() -> Result<()>,
) -> Result<()> {
    let location = Location::lock(executable, data_dir)?;
    // Rollback records cancellation under these same installation locks. Test
    // it here, before we can initiate recovery on behalf of this Prepare.
    check_cancellation()?;
    if let Some(journal) = location.read_journal()?
        && journal.operation != operation
    {
        recover_journal(paths, location, journal, executable, data_dir)?;
    }
    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum RecoveryOutcome {
    NoJournal,
    AlreadyClean(String),
    CompletedCleanup(String),
    Recovered(String),
}

/// A standalone update owns no pane migration, so an interrupted installation
/// can be restored before trying again. Session-owned journals require their
/// coordinator to decide commit versus recovery from actual pane ownership.
pub(crate) fn recover_standalone(
    paths: &yinz_runtime::RuntimePaths,
    executable: &Path,
    data_dir: &Path,
) -> Result<RecoveryOutcome> {
    let location = Location::lock(executable, data_dir)?;
    let Some(journal) = location.read_journal()? else {
        let claim = read_json::<Claim>(&location.claim)?;
        anyhow::ensure!(
            !claim.is_some_and(|claim| claim.executable == location.executable),
            missing_journal(&location.claim, &location.journal)
        );
        return Ok(RecoveryOutcome::NoJournal);
    };
    let operation = journal.operation.clone();
    if journal.status.terminal() {
        let removed = Transaction { location, journal }.cleanup()?;
        return Ok(if removed {
            RecoveryOutcome::CompletedCleanup(operation)
        } else {
            RecoveryOutcome::AlreadyClean(operation)
        });
    }
    recover_journal(paths, location, journal, executable, data_dir)?;
    Ok(RecoveryOutcome::Recovered(operation))
}

/// Whether `operation` updates a session of this data directory, and its coordinator still decides.
pub(crate) fn unfinished_on_this_host(data_dir: &Path, operation: &str) -> Result<bool> {
    let session = data_dir.join("updates").join(operation);
    if !session
        .join("journal.json")
        .try_exists()
        .context("inspect interrupted session update")?
    {
        return Ok(false);
    }
    let journal = yinz_runtime::session_update::read_journal(&session)?;
    Ok(!matches!(
        journal["phase"].as_str(),
        Some("Complete" | "Failed")
    ))
}

fn recover_journal(
    paths: &yinz_runtime::RuntimePaths,
    location: Location,
    journal: Journal,
    executable: &Path,
    data_dir: &Path,
) -> Result<()> {
    if !journal.status.terminal() && !journal.operation.starts_with("standalone-") {
        let operation = journal.operation.clone();
        let mut transaction = Transaction { location, journal };
        // The coordinator that staged this can run on another host, and it leaves the files here
        // when it cannot reach this one any more. No recovery on this host can ask it, so rely
        // on the record of what happened here. Anything that may have been published stays.
        if transaction.unpublished()
            && crate::live_update::discard_foreign_staging(
                executable,
                data_dir,
                &operation,
                || transaction.rollback(),
            )?
        {
            return Ok(());
        }
        anyhow::ensure!(
            unfinished_on_this_host(data_dir, &operation)?,
            "{} has the release of session update {operation}, whose session is not on this \
             host, or whose record here has ended. \
             Nothing was changed, because only the session's host knows whether the update was committed. \
             Run `yinz update --recover --session SESSION` there. It finishes the update, or \
             prints the command to run here. Do not guess: accepting an update that was not \
             committed would block its rollback, and undoing one that was committed would leave \
             this client on the old release",
            transaction.location.executable.display()
        );
        // The coordinator invokes participant helpers which acquire these locks.
        drop(transaction);
        crate::live_update::recover_operation(paths, data_dir, &operation)
            .context("recover interrupted session update; retry with `yinz update --recover` (using the original --data-dir)")?;
        let location = Location::lock(executable, data_dir)?;
        let Some(journal) = location.read_journal()? else {
            return Ok(());
        };
        anyhow::ensure!(journal.status.terminal(),
            "session recovery left an unfinished installation; run yinz update --recover with the original --data-dir");
        return finish_standalone(Transaction { location, journal });
    }
    finish_standalone(Transaction { location, journal })
}

fn finish_standalone(mut transaction: Transaction) -> Result<()> {
    if transaction.status() == Status::Committed {
        transaction.commit()
    } else {
        transaction.rollback()
    }
}

#[cfg(test)]
#[path = "../unit/update_transaction.rs"]
mod tests;
