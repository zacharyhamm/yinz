//! Private records shared by ANSI replacement and the native-window entry point.
pub mod native_input;

use super::{read_bounded, run_resume};
#[cfg(feature = "attachment-test-support")]
pub use native_input::test_hooks;
pub use native_input::{
    discard_unclaimed, entry_failure_report, input_error, open_input, publisher_support_report,
    record_recoverable, remote_target_support_report, support_report, Admitted, AttemptTicket,
    AttemptWatch, BoundRecord, CleanupOutcome, Direction, EntryArgs, EntryOutcome,
    ExecutableIdentity, Executables, NativeBinding, NativeInput, NativeInputError,
    PinnedExecutable, ProbeReport, Relinquished, Role, ENTRY_CODE_PREFIX,
};
use nix::{
    fcntl::{openat, Flock, FlockArg, OFlag},
    sys::stat::{fstatat, Mode},
    unistd::{geteuid, unlinkat, UnlinkatFlags},
};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::{
    ffi::OsString,
    fs::{File, OpenOptions, Permissions},
    io::{self, Seek, SeekFrom, Write},
    os::unix::{
        fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::Command,
    sync::Arc,
};
use yinz_runtime::{errors::prelude::*, RuntimePaths};
use yinz_types::{data::SessionConnection, update_client::RESUME_ARG};

const FILE_PREFIX: &str = ".yinz-client-resume-";
const NATIVE_FILE: &str = ".yinz-client-resume-native";
const DIR_PREFIX: &str = ".yr-";
pub const MAX_RESUME_BYTES: usize = 4 * 1024 * 1024;
/// Version 3 carries the destination-issued grant and is reopened through the unleased entry.
/// Versions 1 and 2 are historical.
pub const NATIVE_RECORD_VERSION: u32 = 3;
/// The bound record written for executable replacement and rollback. Only the leased entry
/// accepts it.
pub const BOUND_RECORD_VERSION: u32 = 4;
#[derive(Debug)]
pub struct RecordTooLarge;

impl std::fmt::Display for RecordTooLarge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("client resume state exceeded its 4 MiB limit")
    }
}
impl std::error::Error for RecordTooLarge {}

#[derive(Debug, Clone)]
pub(crate) struct Resume {
    pub operation: String,
    pub source_client: yinz_types::data::ClientId,
    pub cli_args: yinz_cli::args::CliArgs,
    pub config: yinz_config::config::Config,
    /// The session's layout dir, which decides how `config` is written. It is not in the record.
    pub layout_dir: Option<PathBuf>,
    pub options: yinz_types::input::options::Options,
    pub remote_host: Option<String>,
    pub target: SessionConnection,
}

impl Serialize for Resume {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let config = self
            .config
            .to_transfer_string(self.layout_dir.as_deref())
            .map_err(serde::ser::Error::custom)?;
        ResumeFile {
            operation: self.operation.clone(),
            source_client: self.source_client,
            cli_args: self.cli_args.clone(),
            config,
            options: self.options.clone(),
            remote_host: self.remote_host.clone(),
            target: self.target.clone(),
        }
        .serialize(serializer)
    }
}

/// A [`Resume`] as written, its configuration still KDL text: layouts its actions name resolve
/// against the session's layout dir, which only the resumed process can find.
#[derive(Serialize, Deserialize)]
struct ResumeFile {
    operation: String,
    source_client: yinz_types::data::ClientId,
    cli_args: yinz_cli::args::CliArgs,
    config: String,
    options: yinz_types::input::options::Options,
    remote_host: Option<String>,
    target: SessionConnection,
}

impl Resume {
    pub(crate) fn decode(bytes: &[u8], search: &yinz_runtime::ConfigSearch) -> Result<Self> {
        let file: ResumeFile =
            serde_json::from_slice(bytes).context("decode client resume state")?;
        let layout_dir =
            yinz_config::config::session_layout_dir(file.cli_args.config_dir.as_deref(), search);
        let config =
            yinz_config::config::Config::from_kdl_in(&file.config, None, layout_dir.as_deref())
                .map_err(|error| anyhow!("{error}"))
                .context("decode resumed client configuration")?;
        Ok(Self {
            operation: file.operation,
            source_client: file.source_client,
            cli_args: file.cli_args,
            config,
            layout_dir,
            options: file.options,
            remote_host: file.remote_host,
            target: file.target,
        })
    }
}

pub(crate) struct Restart {
    pub executable: PathBuf,
    pub resume: Resume,
}

impl Restart {
    /// Called only after all terminal modes have been restored. A failed exec leaves the old
    /// client alive, and the caller reconnects it instead of claiming replacement succeeded.
    pub fn exec(&self) -> Result<()> {
        let mut file = tempfile::Builder::new()
            .prefix(FILE_PREFIX)
            .tempfile()
            .context("create private client resume file")?;
        write_record(file.as_file_mut(), &self.resume)?;
        let error = Command::new(&self.executable)
            .arg(RESUME_ARG)
            .arg(file.path())
            .exec();
        // The temporary file remains owned here on failure and is removed by Drop.
        Err(error).context("replace attached client executable")
    }
}

struct BoundedWriter<W> {
    writer: W,
    remaining: usize,
    oversized: bool,
}

impl<W: Write> Write for BoundedWriter<W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > self.remaining {
            self.oversized = true;
            return Err(io::Error::other(
                "client resume state exceeded its 4 MiB limit",
            ));
        }
        let count = self.writer.write(bytes)?;
        self.remaining -= count;
        Ok(count)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.writer.flush()
    }
}

fn write_record(file: &mut File, value: &impl Serialize) -> Result<()> {
    let bounded = BoundedWriter {
        writer: file,
        remaining: MAX_RESUME_BYTES,
        oversized: false,
    };
    let mut writer = io::BufWriter::new(bounded);
    let encoded = serde_json::to_writer(&mut writer, value)
        .context("write client resume state")
        .and_then(|()| writer.flush().context("flush client resume state"));
    if writer.get_ref().oversized {
        return Err(RecordTooLarge.into());
    }
    encoded?;
    writer
        .get_ref()
        .writer
        .sync_all()
        .context("sync client resume state")
}

#[derive(Deserialize)]
struct Discriminator {
    #[serde(default, deserialize_with = "present")]
    kind: Option<serde_json::Value>,
    #[serde(default, deserialize_with = "present")]
    version: Option<serde_json::Value>,
}

// Preserve explicit null so an invalid discriminator never falls through to the ANSI decoder.
fn present<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<serde_json::Value>, D::Error> {
    serde_json::Value::deserialize(deserializer).map(Some)
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct NativeEnvelope<T> {
    kind: String,
    version: u32,
    state: T,
}

enum Kind {
    Ansi,
    Native,
    Bound,
    HistoricalNative(u64),
}

fn kind(bytes: &[u8]) -> Result<Kind> {
    let header: Discriminator =
        serde_json::from_slice(bytes).map_err(|_| anyhow!("invalid client resume JSON"))?;
    match (header.kind, header.version) {
        (None, None) => Ok(Kind::Ansi),
        (Some(kind), Some(version))
            if kind.as_str() == Some("native")
                && version.as_u64() == Some(u64::from(NATIVE_RECORD_VERSION)) =>
        {
            Ok(Kind::Native)
        },
        (Some(kind), Some(version))
            if kind.as_str() == Some("native")
                && version.as_u64() == Some(u64::from(BOUND_RECORD_VERSION)) =>
        {
            Ok(Kind::Bound)
        },
        (Some(kind), Some(version))
            if kind.as_str() == Some("native")
                && version.as_u64().is_some_and(|version| {
                    (1..u64::from(NATIVE_RECORD_VERSION)).contains(&version)
                }) =>
        {
            Ok(Kind::HistoricalNative(version.as_u64().unwrap_or_default()))
        },
        _ => bail!("unsupported client resume record kind or version"),
    }
}

fn validate_name(path: &Path) -> Result<&std::ffi::OsStr> {
    path.file_name()
        .filter(|name| name.to_string_lossy().starts_with(FILE_PREFIX))
        .context("invalid client resume file name")
}

fn validate_file(file: &File) -> Result<std::fs::Metadata> {
    validate_owner(file, geteuid().as_raw())
}

fn validate_owner(file: &File, expected_uid: u32) -> Result<std::fs::Metadata> {
    let metadata = file.metadata().context("inspect client resume state")?;
    anyhow::ensure!(
        metadata.is_file() && metadata.uid() == expected_uid && metadata.mode() & 0o077 == 0,
        "client resume state must be a private file owned by this user"
    );
    Ok(metadata)
}

/// The native callbacks of the `--resume-client` entry. Each runs only after every input check
/// passed, and it alone decides whether to consume its input.
pub struct NativeCallbacks<'a> {
    /// Receives a claimed v3 record from the unleased entry.
    pub reopen: Box<dyn FnOnce(Arc<RuntimePaths>, NativeClaim) -> Result<i32> + 'a>,
    /// Receives a verified bound input from the leased entry.
    pub admit: Box<dyn FnOnce(Arc<RuntimePaths>, NativeInput) -> Result<i32> + 'a>,
}

/// The `--resume-client` entry shared by the yinz executable and test fixtures. `args` follow
/// the flag: a record path, optionally followed by the leased `--native-entry <revision>
/// --native-expect <direction> <sequence> <fingerprint>` arguments. Malformed or unsupported
/// arguments are refused before any record entry is opened. Without `native`, native records
/// and leased entries are refused.
pub fn entry(
    paths: Arc<RuntimePaths>,
    args: &[OsString],
    native: Option<NativeCallbacks<'_>>,
) -> Result<i32> {
    let EntryArgs { path, expectation } = EntryArgs::parse(args)?;
    match (expectation, native) {
        (None, Some(native)) => dispatch_resume(paths, &path, native.reopen),
        (None, None) => resume_client(paths, &path),
        (Some(_), None) => bail!("this build does not support native client resume"),
        (Some(expectation), Some(native)) => {
            (native.admit)(paths, open_input(&path, &expectation)?)
        },
    }
}

/// The unleased entry. Inspect the discriminator before opening a terminal. Native callers must
/// claim and decode again under the file lock before using the body or making any window/IPC
/// side effects. Bound records require the leased entry and are refused here untouched.
pub fn dispatch_resume(
    paths: Arc<RuntimePaths>,
    path: &Path,
    native: impl FnOnce(Arc<RuntimePaths>, NativeClaim) -> Result<i32>,
) -> Result<i32> {
    validate_name(path)?;
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
        .open(path)
        .context("open client resume state")?;
    validate_file(&file)?;
    let bytes = read_bounded(file, MAX_RESUME_BYTES as u64)?;
    match kind(&bytes)? {
        Kind::Native => native(paths, NativeClaim::open(path)?),
        Kind::Bound => bail!(NativeInputError::UnsupportedRecord(
            "bound native records require a leased entry"
        )),
        Kind::HistoricalNative(version) => {
            let _claim = NativeClaim::open(path)?;
            bail!("historical native resume v{version} records cannot be reopened")
        },
        Kind::Ansi => {
            let resume = Resume::decode(&bytes, paths.config())?;
            std::fs::remove_file(path).context("remove consumed client resume state")?;
            run_resume(paths, resume, true)
        },
    }
}

pub fn resume_client(paths: Arc<RuntimePaths>, path: &Path) -> Result<i32> {
    dispatch_resume(paths, path, |_, _| {
        bail!("this build does not support native client resume")
    })
}

/// Open a record directory without following a final symbolic link, and require this user's
/// ownership and mode 0700.
fn pin_directory(directory: &Path) -> Result<File> {
    let parent = OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_DIRECTORY | nix::libc::O_NOFOLLOW | nix::libc::O_CLOEXEC)
        .open(directory)
        .context("pin native resume directory")?;
    let metadata = parent
        .metadata()
        .context("inspect native resume directory")?;
    anyhow::ensure!(
        metadata.uid() == geteuid().as_raw() && metadata.mode() & 0o7777 == 0o700,
        "native resume directory must be owned by this user with mode 0700"
    );
    Ok(parent)
}

/// Create a fresh `.yr-*` 0700 directory under a root owned by this user that no one else can
/// write. The caller owns its removal.
fn create_private_dir(root: &Path) -> Result<PathBuf> {
    let root = root.canonicalize().context("resolve native resume root")?;
    let metadata = root.metadata().context("inspect native resume root")?;
    let uid = geteuid().as_raw();
    anyhow::ensure!(
        metadata.is_dir() && metadata.uid() == uid && metadata.mode() & 0o022 == 0,
        "unsafe native resume root"
    );
    let dir = tempfile::Builder::new()
        .prefix(DIR_PREFIX)
        .permissions(Permissions::from_mode(0o700))
        .tempdir_in(root)
        .context("create private native resume directory")?;
    Ok(dir.into_path())
}

struct RecordEntry {
    parent: File,
    directory: PathBuf,
    name: OsString,
}

impl RecordEntry {
    fn open(path: &Path) -> Result<Self> {
        let name = validate_name(path)?.to_owned();
        anyhow::ensure!(name == NATIVE_FILE, "invalid native resume file name");
        let directory = path
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
            .context("missing native resume directory")?
            .to_owned();
        let parent = pin_directory(&directory)?;
        Ok(Self {
            parent,
            directory,
            name,
        })
    }

    fn verify(&self, file: &File) -> Result<std::fs::Metadata> {
        let metadata = validate_file(file)?;
        anyhow::ensure!(
            metadata.nlink() == 1 && metadata.mode() & 0o7777 == 0o600,
            "native resume state requires one link and mode 0600"
        );
        let entry = fstatat(
            &self.parent,
            self.name.as_os_str(),
            nix::fcntl::AtFlags::AT_SYMLINK_NOFOLLOW,
        )
        .context("inspect linked native resume state")?;
        anyhow::ensure!(
            i128::from(entry.st_dev) == i128::from(metadata.dev())
                && i128::from(entry.st_ino) == i128::from(metadata.ino()),
            "native resume pathname no longer refers to the claimed file"
        );
        Ok(metadata)
    }

    fn unlink(&self, file: &File) -> Result<()> {
        self.verify(file)?;
        unlinkat(
            &self.parent,
            self.name.as_os_str(),
            UnlinkatFlags::NoRemoveDir,
        )
        .context("remove consumed native resume state")
    }

    fn path(&self) -> PathBuf {
        self.directory.join(&self.name)
    }

    fn remove_pinned_directory(&self) {
        if let Ok(current) = std::fs::symlink_metadata(&self.directory)
            && let Ok(pinned) = self.parent.metadata()
            && (current.dev(), current.ino()) == (pinned.dev(), pinned.ino())
        {
            // remove_dir refuses a directory that still holds any entry.
            let _ = std::fs::remove_dir(&self.directory);
        }
    }
}

/// A cooperative, exclusive claim on a v3 record, pinned to the actual directory entry.
/// Drop releases the lock without consuming the state so a failed launch can be retried.
pub struct NativeClaim {
    entry: RecordEntry,
    file: Flock<File>,
}

impl NativeClaim {
    fn open(path: &Path) -> Result<Self> {
        let entry = RecordEntry::open(path)?;
        let file = openat(
            &entry.parent,
            entry.name.as_os_str(),
            OFlag::O_RDONLY | OFlag::O_NOFOLLOW | OFlag::O_NONBLOCK | OFlag::O_CLOEXEC,
            Mode::empty(),
        )
        .context("open native resume state")?
        .into();
        Self::lock(entry, file)
    }

    fn lock(entry: RecordEntry, file: File) -> Result<Self> {
        let file = Flock::lock(file, FlockArg::LockExclusiveNonblock)
            .map_err(|(_, error)| error)
            .context("claim native resume state")?;
        entry.verify(&file)?;
        Ok(Self { entry, file })
    }

    pub fn decode<T: DeserializeOwned>(&self) -> Result<T> {
        self.entry.verify(&self.file)?;
        let bytes = read_bounded(
            self.file
                .try_clone()
                .context("duplicate native resume descriptor")?,
            MAX_RESUME_BYTES as u64,
        )?;
        anyhow::ensure!(
            matches!(kind(&bytes)?, Kind::Native),
            "expected a native resume record"
        );
        let envelope: NativeEnvelope<T> = serde_json::from_slice(&bytes)
            .map_err(|_| anyhow!("invalid native client resume state"))?;
        Ok(envelope.state)
    }

    /// The claimed pathname, for diagnostics that keep the record.
    pub fn path(&self) -> PathBuf {
        self.entry.path()
    }

    /// Remove the claimed record and then its private directory, if that directory is still
    /// the pinned one and now empty. Only the claimed entry is unlinked, so a replacement
    /// entry or an unexpected file keeps the directory.
    pub fn consume(self) -> Result<()> {
        self.entry.unlink(&self.file)?;
        self.entry.remove_pinned_directory();
        Ok(())
    }
}

/// A private v3 native record owned by the capturing caller. Failure removes only
/// the original entry and an empty directory, retaining any unexpected replacement entry.
/// Executable replacement writes a [`BoundRecord`] instead.
pub struct NativeRecord {
    entry: RecordEntry,
    file: File,
}

impl NativeRecord {
    pub fn create(paths: &RuntimePaths) -> Result<Self> {
        yinz_runtime::shared::ensure_secure_dir(paths.tmp_dir())
            .context("prepare native resume temporary root")?;
        Self::create_at(paths.tmp_dir())
    }

    fn create_at(root: &Path) -> Result<Self> {
        let dir = create_private_dir(root)?;
        let entry = match RecordEntry::open(&dir.join(NATIVE_FILE)) {
            Ok(entry) => entry,
            Err(error) => {
                let _ = std::fs::remove_dir(&dir);
                return Err(error);
            },
        };
        let file: File = match openat(
            &entry.parent,
            entry.name.as_os_str(),
            OFlag::O_RDWR | OFlag::O_CREAT | OFlag::O_EXCL | OFlag::O_CLOEXEC,
            Mode::S_IRUSR | Mode::S_IWUSR,
        ) {
            Ok(fd) => fd.into(),
            Err(error) => {
                let _ = std::fs::remove_dir(&dir);
                return Err(error).context("create native resume state");
            },
        };
        Ok(Self { entry, file })
    }

    pub fn write(&mut self, state: &impl Serialize) -> Result<()> {
        self.entry.verify(&self.file)?;
        self.file
            .set_len(0)
            .context("reset unclaimed native resume record")?;
        self.file
            .seek(SeekFrom::Start(0))
            .context("rewind native resume record")?;
        write_record(
            &mut self.file,
            &NativeEnvelope {
                kind: "native".into(),
                version: NATIVE_RECORD_VERSION,
                state,
            },
        )?;
        self.entry
            .parent
            .sync_all()
            .context("sync native resume directory")
    }

    pub fn path(&self) -> PathBuf {
        self.entry.path()
    }
}

impl Drop for NativeRecord {
    fn drop(&mut self) {
        let _ = self.entry.unlink(&self.file);
        self.entry.remove_pinned_directory();
    }
}

#[cfg(test)]
#[path = "../unit/resume.rs"]
mod tests;
