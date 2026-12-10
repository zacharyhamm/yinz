//! Bound native resume inputs for forward and rollback executables.
//!
//! A launcher (the update coordinator or participant) owns one record directory: a pinned
//! private 0700 `.yr-*` directory holding these 0600, singly linked entries.
//!
//! - `.yinz-client-resume-native`, the immutable **original**, and
//!   `.yinz-client-resume-native-backup`, its **backup**. Both are bound v4 records with
//!   identical state. Each binds the operation, original client, its role, the pinned forward and
//!   rollback executable identities and the SHA-256 of the serialized state. Neither carries a
//!   grant, because grants are re-issued and a rollback may target another destination.
//! - `.yinz-client-resume-native-attempt`, the launcher-owned **attempt entry**. It names the
//!   authorized direction, a strictly increasing sequence and the current destination grant
//!   ([`update_client::NativeClaim`]). [`BoundRecord::authorize`] replaces it atomically before
//!   every exec, through the staging name `.yinz-client-resume-native-attempt-next`, which is
//!   never accepted as input.
//! - `.yinz-client-resume-native-consumed`, the **consumption marker**. [`NativeInput::consume`]
//!   writes and syncs it before unlinking the original. A missing original is therefore either a
//!   verified prior consumption (marker present and bound) or a failure, never a fallback. When
//!   a newer attempt finishes a consumption that a crashed attempt began, it republishes the
//!   marker under its own attempt through the staging name
//!   `.yinz-client-resume-native-consumed-next`, which is never accepted as input.
//!
//! The executable entry (`--resume-client <original> --native-entry 1 --native-expect
//! <direction> <sequence> <fingerprint>`) accepts an input only when argv names the current
//! attempt. It selects the original, or, once the original was consumed by an older attempt in
//! either direction, the backup. All checks run before the caller's callback, so this module
//! makes no window or IPC side effects.
//!
//! # Locks and handback
//!
//! Claims are exclusive `flock`s on `O_CLOEXEC` descriptors owned only by [`NativeInput`] and
//! [`Admitted`]. They are never stolen, broken by age or revoked from another process. A later
//! launch that meets a held lock fails with the non-destructive [`NativeInputError::Busy`]; its
//! caller decides when to retry. A launcher revokes live authority by authorizing a newer
//! attempt. A live holder observes that through `authority_current()` (or the equivalent
//! server signal) and must then call `relinquish()`. Holder death releases the lock, because the
//! descriptor closes on exec in any helper the holder spawns. A holder must not fork without
//! exec while it holds a claim.
use super::{
    create_private_dir, kind, pin_directory, validate_name, Kind, RecordTooLarge,
    BOUND_RECORD_VERSION, MAX_RESUME_BYTES, NATIVE_FILE, NATIVE_RECORD_VERSION,
};
use crate::update::read_bounded;
use nix::{
    errno::Errno,
    fcntl::{openat, renameat, AtFlags, Flock, FlockArg, OFlag},
    sys::stat::{fstatat, Mode},
    unistd::{geteuid, unlinkat, UnlinkatFlags},
};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::value::RawValue;
use sha2::{Digest, Sha256};
use std::{
    ffi::{OsStr, OsString},
    fs::File,
    io::Write,
    os::unix::{fs::MetadataExt, process::CommandExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};
use yinz_runtime::{errors::prelude::*, RuntimePaths};
use yinz_types::{
    data::ClientId,
    update_client::{
        self, NATIVE_CLIPBOARD_PUBLISHER_LEASE_REVISION, NATIVE_CLIPBOARD_PUBLISHER_SUPPORT_ARG,
        NATIVE_ENTRY_ARG, NATIVE_EXPECT_ARG, NATIVE_INPUT_ENTRY_REVISION, NATIVE_INPUT_SUPPORT_ARG,
        NATIVE_REMOTE_TARGET_REVISION, NATIVE_REMOTE_TARGET_SUPPORT_ARG, RESUME_ARG,
    },
};

pub const ORIGINAL_FILE: &str = NATIVE_FILE;
pub const BACKUP_FILE: &str = ".yinz-client-resume-native-backup";
pub const MARKER_FILE: &str = ".yinz-client-resume-native-consumed";
pub const ATTEMPT_FILE: &str = ".yinz-client-resume-native-attempt";
pub const STAGING_FILE: &str = ".yinz-client-resume-native-attempt-next";
pub const MARKER_STAGING_FILE: &str = ".yinz-client-resume-native-consumed-next";
/// The native record versions the unleased `--resume-client <path>` entry accepts.
pub const UNLEASED_RECORD_VERSIONS: [u32; 1] = [NATIVE_RECORD_VERSION];
pub const ATTEMPT_RECORD_VERSION: u32 = 1;
const MARKER_RECORD_VERSION: u32 = 1;
const ATTEMPT_KIND: &str = "native-attempt";
const MARKER_KIND: &str = "native-consumed";
const SMALL_RECORD_BYTES: u64 = 64 * 1024;
const UNSUPPORTED: &str = "this build does not support native client resume";
/// How much of a support probe's stdout and stderr a refusal keeps.
const PROBE_OUTPUT_LIMIT: usize = 4096;

/// The exact support this executable reports for [`NATIVE_INPUT_SUPPORT_ARG`]. Launchers
/// require byte equality before exec, so an older or newer entry is never handed a record it
/// would misread.
pub fn support_report(native: bool) -> Result<String> {
    anyhow::ensure!(native, UNSUPPORTED);
    Ok(format!(
        r#"{{"record":{BOUND_RECORD_VERSION},"unleased":[{}],"attempt":{ATTEMPT_RECORD_VERSION},"entry":{NATIVE_INPUT_ENTRY_REVISION}}}"#,
        UNLEASED_RECORD_VERSIONS
            .map(|version| version.to_string())
            .join(",")
    ))
}

/// The exact Linux clipboard publisher lease support this executable reports for
/// [`NATIVE_CLIPBOARD_PUBLISHER_SUPPORT_ARG`]. Only a Linux build with the native terminal
/// serves and claims publisher leases (#333); every other build refuses the probe.
pub fn publisher_support_report(supported: bool) -> Result<String> {
    anyhow::ensure!(
        supported,
        "this build does not support the native clipboard publisher lease"
    );
    Ok(format!(
        r#"{{"publisher_lease":{NATIVE_CLIPBOARD_PUBLISHER_LEASE_REVISION}}}"#
    ))
}

/// The exact remote-target support this executable reports for
/// [`NATIVE_REMOTE_TARGET_SUPPORT_ARG`] (#260): a native build whose successors admit a bound
/// record naming an SSH host and reattach through a fresh forward. Every other build refuses
/// the probe.
pub fn remote_target_support_report(supported: bool) -> Result<String> {
    anyhow::ensure!(
        supported,
        "this build does not support native resume against a remote target"
    );
    Ok(format!(
        r#"{{"remote_target":{NATIVE_REMOTE_TARGET_REVISION}}}"#
    ))
}

/// A named entry of a bound record directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Entry {
    Original,
    Backup,
    Marker,
    Attempt,
    Staging,
    MarkerStaging,
}

impl Entry {
    const ALL: [Self; 6] = [
        Self::Original,
        Self::Backup,
        Self::Marker,
        Self::MarkerStaging,
        Self::Attempt,
        Self::Staging,
    ];

    pub fn file_name(self) -> &'static str {
        match self {
            Self::Original => ORIGINAL_FILE,
            Self::Backup => BACKUP_FILE,
            Self::Marker => MARKER_FILE,
            Self::Attempt => ATTEMPT_FILE,
            Self::Staging => STAGING_FILE,
            Self::MarkerStaging => MARKER_STAGING_FILE,
        }
    }
}

impl std::fmt::Display for Entry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Original => "original",
            Self::Backup => "backup",
            Self::Marker => "consumption marker",
            Self::Attempt => "attempt entry",
            Self::Staging => "staged attempt entry",
            Self::MarkerStaging => "staged consumption marker",
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BindingField {
    Operation,
    SourceClient,
    Role,
    Direction,
    Executable,
    StateDigest,
}

/// Typed refusals. Callers branch on these through [`input_error`] instead of parsing text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NativeInputError {
    /// The entry name no longer exists. For the original this is reported only through
    /// [`Self::MissingWithoutConsumption`] or a consumed-original selection.
    EntryMissing(Entry),
    /// The name now refers to another inode than the descriptor that was verified.
    EntryRebound(Entry),
    /// Wrong owner, mode, link count, type or a symbolic link.
    Unsafe(Entry, &'static str),
    /// Another live claimant holds the entry's lock.
    Busy(Entry),
    /// Another launcher is authorizing an attempt for this record.
    AuthorizeBusy,
    /// argv does not name the current attempt (older sequence or superseded grant), or the
    /// attempt was replaced while the input was being claimed.
    StaleAttempt,
    BindingMismatch(BindingField),
    /// The original is gone and no consumption marker records why.
    MissingWithoutConsumption,
    /// The original was consumed by this very attempt: authorize a newer attempt to recover.
    AlreadyConsumedByAttempt,
    /// The executable's identity differs from the one the record binds for this direction.
    IdentityMismatch,
    /// A grant from the attempt's destination that is older than the current attempt's.
    OlderGeneration,
    /// The entry argv is malformed or names an unsupported revision.
    UnsupportedEntry(&'static str),
    /// The record is not a bound native record (or a bound record reached the unleased entry).
    UnsupportedRecord(&'static str),
    /// `execve` failed with this OS error. The launcher still owns the record.
    ExecFailed(i32),
    /// The executable's support probe did not print this build's exact report: an executable
    /// that predates the probe, a build without native resume, another record or entry revision,
    /// or a probe that crashed. The report says which.
    UnsupportedExecutable(ProbeReport),
    /// The executable's publisher lease probe did not print this build's exact report, so it
    /// cannot claim a Linux clipboard publisher lease. Lease-free launches are unaffected.
    UnsupportedPublisher(ProbeReport),
    /// The executable's remote-target probe did not print this build's exact report, so it
    /// cannot admit a remote window's record (#260). Local launches are unaffected.
    UnsupportedRemoteTarget(ProbeReport),
}

/// What a failed support probe reported. Output is truncated to a bounded length and decoded
/// lossily, so it is safe to log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeReport {
    /// The exit code, or `None` when a signal ended the probe.
    pub exit_code: Option<i32>,
    /// The terminating signal, if any.
    pub signal: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

impl ProbeReport {
    fn of(output: &std::process::Output) -> Self {
        use std::os::unix::process::ExitStatusExt;
        let bounded = |bytes: &[u8]| {
            let mut text =
                String::from_utf8_lossy(&bytes[..bytes.len().min(PROBE_OUTPUT_LIMIT)]).into_owned();
            if bytes.len() > PROBE_OUTPUT_LIMIT {
                text.push_str("...");
            }
            text
        };
        Self {
            exit_code: output.status.code(),
            signal: output.status.signal(),
            stdout: bounded(&output.stdout),
            stderr: bounded(&output.stderr),
        }
    }
}

impl std::fmt::Display for ProbeReport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match (self.exit_code, self.signal) {
            (Some(code), _) => write!(f, "exit status {code}")?,
            (None, Some(signal)) => write!(f, "terminated by signal {signal}")?,
            (None, None) => f.write_str("unknown exit status")?,
        }
        write!(
            f,
            ", stdout {:?}, stderr {:?}",
            self.stdout.trim_end(),
            self.stderr.trim_end()
        )
    }
}

impl NativeInputError {
    /// A stable token for logs and cross-process reports.
    pub fn code(&self) -> &'static str {
        match self {
            Self::EntryMissing(_) => "entry-missing",
            Self::EntryRebound(_) => "entry-rebound",
            Self::Unsafe(..) => "unsafe",
            Self::Busy(_) => "busy",
            Self::AuthorizeBusy => "authorize-busy",
            Self::StaleAttempt => "stale-attempt",
            Self::BindingMismatch(_) => "binding-mismatch",
            Self::MissingWithoutConsumption => "missing-without-consumption",
            Self::AlreadyConsumedByAttempt => "already-consumed-by-attempt",
            Self::IdentityMismatch => "identity-mismatch",
            Self::OlderGeneration => "older-generation",
            Self::UnsupportedEntry(_) => "unsupported-entry",
            Self::UnsupportedRecord(_) => "unsupported-record",
            Self::ExecFailed(_) => "exec-failed",
            Self::UnsupportedExecutable(_) => "unsupported-executable",
            Self::UnsupportedPublisher(_) => "unsupported-publisher",
            Self::UnsupportedRemoteTarget(_) => "unsupported-remote-target",
        }
    }
}

impl std::fmt::Display for NativeInputError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::EntryMissing(entry) => write!(f, "native resume {entry} is missing"),
            Self::EntryRebound(entry) => write!(
                f,
                "native resume {entry} pathname no longer refers to the verified file"
            ),
            Self::Unsafe(entry, reason) => write!(f, "unsafe native resume {entry}: {reason}"),
            Self::Busy(entry) => write!(f, "native resume {entry} is claimed by another launch"),
            Self::AuthorizeBusy => f.write_str("another launcher is authorizing this native record"),
            Self::StaleAttempt => f.write_str("native resume attempt is no longer authorized"),
            Self::BindingMismatch(field) => {
                write!(f, "native resume input binding mismatch: {field:?}")
            },
            Self::MissingWithoutConsumption => {
                f.write_str("native resume original is missing without a recorded consumption")
            },
            Self::AlreadyConsumedByAttempt => f.write_str(
                "native resume original was already consumed by this attempt; authorize a newer attempt",
            ),
            Self::IdentityMismatch => {
                f.write_str("executable identity differs from the native record binding")
            },
            Self::OlderGeneration => {
                f.write_str("native grant is older than the current attempt's grant")
            },
            Self::UnsupportedEntry(reason) => {
                write!(f, "unsupported native resume entry: {reason}")
            },
            Self::UnsupportedRecord(reason) => write!(f, "{reason}"),
            Self::ExecFailed(errno) => write!(
                f,
                "exec of the pinned native executable failed: {}",
                std::io::Error::from_raw_os_error(*errno)
            ),
            Self::UnsupportedExecutable(report) => write!(
                f,
                "native resume executable does not report this build's input support ({report})"
            ),
            Self::UnsupportedPublisher(report) => write!(
                f,
                "native resume executable does not report this build's clipboard publisher \
                 lease support ({report})"
            ),
            Self::UnsupportedRemoteTarget(report) => write!(
                f,
                "native resume executable does not report this build's remote-target support \
                 ({report})"
            ),
        }
    }
}

impl std::error::Error for NativeInputError {}

/// The typed refusal anywhere in `error`'s context chain.
pub fn input_error(error: &anyhow::Error) -> Option<&NativeInputError> {
    error
        .chain()
        .find_map(|cause| cause.downcast_ref::<NativeInputError>())
}

/// The prefix of the machine-readable line the `--resume-client` entry writes to stderr after a
/// typed refusal.
pub const ENTRY_CODE_PREFIX: &str = "code=";

/// The stderr report of a failed `--resume-client` entry: the error chain on one line, then,
/// for a typed refusal, `code=<token>` with [`NativeInputError::code`] on its own line, so the
/// process that waits on the entry can branch without parsing prose.
pub fn entry_failure_report(error: &anyhow::Error) -> String {
    let mut report = format!("Error: {error:#}");
    if let Some(refusal) = input_error(error) {
        report.push('\n');
        report.push_str(ENTRY_CODE_PREFIX);
        report.push_str(refusal.code());
    }
    report
}

type Checked<T> = std::result::Result<T, NativeInputError>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Direction {
    Forward,
    Rollback,
}

impl Direction {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Forward => "forward",
            Self::Rollback => "rollback",
        }
    }

    fn parse(text: &OsStr) -> Option<Self> {
        match text.to_str()? {
            "forward" => Some(Self::Forward),
            "rollback" => Some(Self::Rollback),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Original,
    Backup,
}

impl Role {
    fn entry(self) -> Entry {
        match self {
            Self::Original => Entry::Original,
            Self::Backup => Entry::Backup,
        }
    }
}

/// `(dev, ino, size)` of an executable file. On Linux the running identity comes from
/// `/proc/self/exe`, which keeps the running inode after the install path is replaced. On macOS
/// it is the metadata of `current_exe()`, which is path-based and therefore weaker.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExecutableIdentity {
    pub dev: u64,
    pub ino: u64,
    pub size: u64,
}

impl ExecutableIdentity {
    pub fn current() -> Result<Self> {
        #[cfg(target_os = "linux")]
        let path = PathBuf::from("/proc/self/exe");
        #[cfg(not(target_os = "linux"))]
        let path = std::env::current_exe().context("locate the running executable")?;
        Self::of_path(&path)
    }

    /// The identity of the file `path` resolves to.
    pub fn of_path(path: &Path) -> Result<Self> {
        let metadata = std::fs::metadata(path).context("inspect native resume executable")?;
        anyhow::ensure!(metadata.is_file(), "native resume executable is not a file");
        Ok(Self::from_metadata(&metadata))
    }

    fn from_metadata(metadata: &std::fs::Metadata) -> Self {
        Self {
            dev: metadata.dev(),
            ino: metadata.ino(),
            size: metadata.size(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Executables {
    pub forward: ExecutableIdentity,
    pub rollback: ExecutableIdentity,
}

impl Executables {
    pub fn get(&self, direction: Direction) -> ExecutableIdentity {
        match direction {
            Direction::Forward => self.forward,
            Direction::Rollback => self.rollback,
        }
    }
}

/// What an immutable original or backup is bound to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NativeBinding {
    pub operation: uuid::Uuid,
    pub source_client: ClientId,
    pub role: Role,
    pub executables: Executables,
    pub state_sha256: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct BoundEnvelope<'a> {
    kind: String,
    version: u32,
    binding: NativeBinding,
    #[serde(borrow)]
    state: &'a RawValue,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct AttemptRecord {
    kind: String,
    version: u32,
    operation: uuid::Uuid,
    source_client: ClientId,
    direction: Direction,
    sequence: u64,
    grant: update_client::NativeClaim,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct FileId {
    dev: u64,
    ino: u64,
}

impl FileId {
    fn of(metadata: &std::fs::Metadata) -> Self {
        Self {
            dev: metadata.dev(),
            ino: metadata.ino(),
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ConsumedMarker {
    kind: String,
    version: u32,
    operation: uuid::Uuid,
    source_client: ClientId,
    direction: Direction,
    sequence: u64,
    grant_fingerprint: String,
    original: FileId,
    state_sha256: String,
}

/// The attempt a launcher authorized and the entry argv names. argv carries only these
/// non-secret values; the full grant stays in the private attempt entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AttemptTicket {
    pub direction: Direction,
    pub sequence: u64,
    pub fingerprint: String,
}

impl AttemptTicket {
    /// The leased entry arguments that follow `--resume-client <original>`.
    pub fn entry_args(&self) -> Vec<OsString> {
        vec![
            NATIVE_ENTRY_ARG.into(),
            NATIVE_INPUT_ENTRY_REVISION.to_string().into(),
            NATIVE_EXPECT_ARG.into(),
            self.direction.as_str().into(),
            self.sequence.to_string().into(),
            self.fingerprint.clone().into(),
        ]
    }
}

/// Parsed `--resume-client` arguments: a path, optionally followed by exactly one leased
/// expectation. Everything is checked before any record entry is opened.
#[derive(Debug, PartialEq, Eq)]
pub struct EntryArgs {
    pub path: PathBuf,
    pub expectation: Option<AttemptTicket>,
}

impl EntryArgs {
    pub fn parse(args: &[OsString]) -> Result<Self> {
        let (path, rest) = args.split_first().context("missing client resume path")?;
        let path = PathBuf::from(path);
        let [entry, revision, expect, direction, sequence, fingerprint] = rest else {
            anyhow::ensure!(
                rest.is_empty(),
                NativeInputError::UnsupportedEntry("malformed native entry arguments")
            );
            return Ok(Self {
                path,
                expectation: None,
            });
        };
        anyhow::ensure!(
            entry == NATIVE_ENTRY_ARG && expect == NATIVE_EXPECT_ARG,
            NativeInputError::UnsupportedEntry("malformed native entry arguments")
        );
        anyhow::ensure!(
            revision.to_str() == Some(NATIVE_INPUT_ENTRY_REVISION.to_string().as_str()),
            NativeInputError::UnsupportedEntry("unsupported native entry revision")
        );
        let direction = Direction::parse(direction).ok_or(NativeInputError::UnsupportedEntry(
            "invalid attempt direction",
        ))?;
        let sequence = sequence
            .to_str()
            .filter(|text| !text.starts_with('+') && !text.starts_with('0'))
            .and_then(|text| text.parse::<u64>().ok())
            .ok_or(NativeInputError::UnsupportedEntry(
                "invalid attempt sequence",
            ))?;
        let fingerprint = fingerprint
            .to_str()
            .filter(|text| {
                text.len() == 64
                    && text
                        .bytes()
                        .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
            })
            .ok_or(NativeInputError::UnsupportedEntry(
                "invalid grant fingerprint",
            ))?
            .to_owned();
        Ok(Self {
            path,
            expectation: Some(AttemptTicket {
                direction,
                sequence,
                fingerprint,
            }),
        })
    }
}

fn state_digest(state: &[u8]) -> String {
    Sha256::digest(state)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// The pinned 0700 record directory and descriptor-relative entry access.
struct PinnedDir {
    parent: File,
    directory: PathBuf,
}

impl PinnedDir {
    fn open(directory: &Path) -> Result<Self> {
        Ok(Self {
            parent: pin_directory(directory)?,
            directory: directory.to_owned(),
        })
    }

    /// Pin the directory of an original-record path.
    fn of_original(path: &Path) -> Result<Self> {
        validate_name(path)?;
        anyhow::ensure!(
            path.file_name() == Some(OsStr::new(ORIGINAL_FILE)),
            NativeInputError::UnsupportedEntry("native inputs are named by their original record")
        );
        let directory = path
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
            .context("missing native resume directory")?;
        Self::open(directory)
    }

    fn path(&self, entry: Entry) -> PathBuf {
        self.directory.join(entry.file_name())
    }

    fn id(&self) -> Result<FileId> {
        Ok(FileId::of(
            &self
                .parent
                .metadata()
                .context("inspect native resume directory")?,
        ))
    }

    fn open_entry(&self, entry: Entry) -> Checked<Option<File>> {
        match openat(
            &self.parent,
            entry.file_name(),
            OFlag::O_RDONLY | OFlag::O_NOFOLLOW | OFlag::O_NONBLOCK | OFlag::O_CLOEXEC,
            Mode::empty(),
        ) {
            Ok(fd) => Ok(Some(fd.into())),
            Err(Errno::ENOENT) => Ok(None),
            Err(Errno::ELOOP) => Err(NativeInputError::Unsafe(entry, "symbolic link")),
            Err(_) => Err(NativeInputError::Unsafe(entry, "cannot open entry")),
        }
    }

    /// Check that `file` is a private, singly linked regular file still linked at `entry`.
    fn verify(&self, entry: Entry, file: &File) -> Checked<FileId> {
        let linked = match fstatat(
            &self.parent,
            entry.file_name(),
            AtFlags::AT_SYMLINK_NOFOLLOW,
        ) {
            Ok(linked) => linked,
            Err(Errno::ENOENT) => return Err(NativeInputError::EntryMissing(entry)),
            Err(_) => return Err(NativeInputError::Unsafe(entry, "cannot inspect entry")),
        };
        let metadata = file
            .metadata()
            .map_err(|_| NativeInputError::Unsafe(entry, "cannot inspect descriptor"))?;
        if i128::from(linked.st_dev) != i128::from(metadata.dev())
            || i128::from(linked.st_ino) != i128::from(metadata.ino())
        {
            return Err(NativeInputError::EntryRebound(entry));
        }
        if !metadata.is_file() || metadata.uid() != geteuid().as_raw() {
            return Err(NativeInputError::Unsafe(
                entry,
                "must be a regular file owned by this user",
            ));
        }
        if metadata.mode() & 0o7777 != 0o600 || metadata.nlink() != 1 {
            return Err(NativeInputError::Unsafe(
                entry,
                "requires mode 0600 and exactly one link",
            ));
        }
        Ok(FileId::of(&metadata))
    }

    /// Open, verify and read a small private entry. `None` when it does not exist.
    fn read_small(&self, entry: Entry) -> Result<Option<(File, FileId, Vec<u8>)>> {
        let Some(file) = self.open_entry(entry)? else {
            return Ok(None);
        };
        let id = self.verify(entry, &file)?;
        let bytes = read_bounded(
            file.try_clone()
                .context("duplicate native resume descriptor")?,
            SMALL_RECORD_BYTES,
        )?;
        Ok(Some((file, id, bytes)))
    }

    fn claim(&self, entry: Entry) -> Checked<Option<Claimed>> {
        let Some(file) = self.open_entry(entry)? else {
            return Ok(None);
        };
        let file = match Flock::lock(file, FlockArg::LockExclusiveNonblock) {
            Ok(file) => file,
            Err((_, Errno::EWOULDBLOCK)) => return Err(NativeInputError::Busy(entry)),
            Err(_) => return Err(NativeInputError::Unsafe(entry, "cannot lock entry")),
        };
        self.verify(entry, &file)?;
        Ok(Some(Claimed { entry, file }))
    }

    fn unlink(&self, entry: Entry, file: &File) -> Result<()> {
        self.verify(entry, file)?;
        unlinkat(&self.parent, entry.file_name(), UnlinkatFlags::NoRemoveDir)
            .with_context(|| format!("remove native resume {entry}"))
    }

    fn sync(&self) -> Result<()> {
        self.parent
            .sync_all()
            .context("sync native resume directory")
    }

    fn create_entry(&self, entry: Entry, bytes: &[u8]) -> Result<()> {
        let mut file: File = openat(
            &self.parent,
            entry.file_name(),
            OFlag::O_WRONLY | OFlag::O_CREAT | OFlag::O_EXCL | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC,
            Mode::S_IRUSR | Mode::S_IWUSR,
        )
        .with_context(|| format!("create native resume {entry}"))?
        .into();
        file.write_all(bytes)
            .with_context(|| format!("write native resume {entry}"))?;
        file.sync_all()
            .with_context(|| format!("sync native resume {entry}"))
    }

    /// Atomically replace the consumption marker: a stale staged marker left by a crashed writer
    /// is removed after verification, then the new marker is staged, synced and renamed over the
    /// current one, and the directory is synced.
    fn replace_marker(&self, bytes: &[u8]) -> Result<()> {
        if let Some(stale) = self.open_entry(Entry::MarkerStaging)? {
            self.unlink(Entry::MarkerStaging, &stale)?;
        }
        self.create_entry(Entry::MarkerStaging, bytes)?;
        renameat(&self.parent, MARKER_STAGING_FILE, &self.parent, MARKER_FILE)
            .context("publish native resume consumption marker")?;
        self.sync()
    }

    /// Whether the attempt entry is still the inode a holder verified.
    fn attempt_is(&self, attempt: FileId) -> Result<bool> {
        match fstatat(&self.parent, ATTEMPT_FILE, AtFlags::AT_SYMLINK_NOFOLLOW) {
            Ok(linked) => Ok(i128::from(linked.st_dev) == i128::from(attempt.dev)
                && i128::from(linked.st_ino) == i128::from(attempt.ino)),
            Err(Errno::ENOENT) => Ok(false),
            Err(error) => Err(error).context("inspect native resume attempt entry"),
        }
    }

    fn read_attempt(&self) -> Result<Option<(File, FileId, AttemptRecord)>> {
        let Some((file, id, bytes)) = self.read_small(Entry::Attempt)? else {
            return Ok(None);
        };
        let attempt: AttemptRecord = serde_json::from_slice(&bytes)
            .map_err(|_| NativeInputError::Unsafe(Entry::Attempt, "invalid attempt entry"))?;
        anyhow::ensure!(
            attempt.kind == ATTEMPT_KIND && attempt.version == ATTEMPT_RECORD_VERSION,
            NativeInputError::Unsafe(Entry::Attempt, "unsupported attempt entry version")
        );
        Ok(Some((file, id, attempt)))
    }

    fn read_marker(&self) -> Result<Option<(FileId, ConsumedMarker)>> {
        let Some((_, id, bytes)) = self.read_small(Entry::Marker)? else {
            return Ok(None);
        };
        let marker: ConsumedMarker = serde_json::from_slice(&bytes)
            .map_err(|_| NativeInputError::Unsafe(Entry::Marker, "invalid consumption marker"))?;
        anyhow::ensure!(
            marker.kind == MARKER_KIND && marker.version == MARKER_RECORD_VERSION,
            NativeInputError::Unsafe(Entry::Marker, "unsupported consumption marker version")
        );
        Ok(Some((id, marker)))
    }
}

/// Read and check a bound body: kind, envelope, and the state digest the binding names.
fn read_bound(file: &File) -> Result<(NativeBinding, Vec<u8>)> {
    let bytes = read_bounded(
        file.try_clone()
            .context("duplicate native resume descriptor")?,
        MAX_RESUME_BYTES as u64,
    )?;
    anyhow::ensure!(
        matches!(kind(&bytes)?, Kind::Bound),
        NativeInputError::UnsupportedRecord(
            "leased native entries accept only bound native records"
        )
    );
    let envelope: BoundEnvelope<'_> = serde_json::from_slice(&bytes)
        .map_err(|_| anyhow!("invalid bound native resume record"))?;
    anyhow::ensure!(
        state_digest(envelope.state.get().as_bytes()) == envelope.binding.state_sha256,
        NativeInputError::BindingMismatch(BindingField::StateDigest)
    );
    let binding = envelope.binding;
    Ok((binding, bytes))
}

struct Claimed {
    entry: Entry,
    file: Flock<File>,
}

/// Each entry's cleanup result. `Retained` names why an entry was left in place, for example
/// an unexpected replacement or a live claim.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EntryOutcome {
    Removed,
    Absent,
    Retained(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CleanupOutcome {
    pub original: EntryOutcome,
    pub backup: EntryOutcome,
    pub marker: EntryOutcome,
    pub attempt: EntryOutcome,
    pub staging: EntryOutcome,
    pub marker_staging: EntryOutcome,
    pub directory: EntryOutcome,
}

impl CleanupOutcome {
    fn absent() -> Self {
        Self {
            original: EntryOutcome::Absent,
            backup: EntryOutcome::Absent,
            marker: EntryOutcome::Absent,
            attempt: EntryOutcome::Absent,
            staging: EntryOutcome::Absent,
            marker_staging: EntryOutcome::Absent,
            directory: EntryOutcome::Absent,
        }
    }

    fn slot(&mut self, entry: Entry) -> &mut EntryOutcome {
        match entry {
            Entry::Original => &mut self.original,
            Entry::Backup => &mut self.backup,
            Entry::Marker => &mut self.marker,
            Entry::Attempt => &mut self.attempt,
            Entry::Staging => &mut self.staging,
            Entry::MarkerStaging => &mut self.marker_staging,
        }
    }

    /// Every entry and the directory are gone, whether removed now or earlier.
    pub fn complete(&self) -> bool {
        [
            &self.original,
            &self.backup,
            &self.marker,
            &self.attempt,
            &self.staging,
            &self.marker_staging,
            &self.directory,
        ]
        .iter()
        .all(|outcome| !matches!(outcome, EntryOutcome::Retained(_)))
    }
}

/// The outcome of [`Admitted::retire`].
pub type RetireOutcome = CleanupOutcome;

/// Remove each entry after verifying it, in order: original, backup, marker, staged marker,
/// attempt entry, staged attempt entry, then the directory. Entries in `held` are verified against their claimed
/// descriptors. Others are claimed without blocking; a live claim keeps the entry.
fn cleanup(dir: &PinnedDir, held: &[&Claimed]) -> CleanupOutcome {
    let mut outcome = CleanupOutcome::absent();
    for entry in Entry::ALL {
        *outcome.slot(entry) = match held.iter().find(|claim| claim.entry == entry) {
            Some(claim) => remove(dir, entry, &claim.file),
            None => match dir.claim(entry) {
                Ok(None) | Err(NativeInputError::EntryMissing(_)) => EntryOutcome::Absent,
                Ok(Some(claim)) => remove(dir, entry, &claim.file),
                Err(error) => EntryOutcome::Retained(error.to_string()),
            },
        };
    }
    let _ = dir.sync();
    outcome.directory = remove_directory(dir);
    outcome
}

fn remove(dir: &PinnedDir, entry: Entry, file: &File) -> EntryOutcome {
    match dir.unlink(entry, file) {
        Ok(()) => EntryOutcome::Removed,
        Err(error) => match input_error(&error) {
            Some(NativeInputError::EntryMissing(_)) => EntryOutcome::Absent,
            _ => EntryOutcome::Retained(format!("{error:#}")),
        },
    }
}

fn remove_directory(dir: &PinnedDir) -> EntryOutcome {
    let Ok(pinned) = dir.id() else {
        return EntryOutcome::Retained("cannot inspect pinned directory".into());
    };
    match std::fs::symlink_metadata(&dir.directory) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => EntryOutcome::Absent,
        Err(error) => EntryOutcome::Retained(error.to_string()),
        Ok(current) if FileId::of(&current) != pinned => {
            EntryOutcome::Retained("directory path was replaced".into())
        },
        Ok(_) => match std::fs::remove_dir(&dir.directory) {
            Ok(()) => EntryOutcome::Removed,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => EntryOutcome::Absent,
            Err(error) => EntryOutcome::Retained(error.to_string()),
        },
    }
}

/// The binding of a record for `operation` and `source_client`: the original's, or once it was
/// consumed, the backup's with a bound consumption marker. Takes no claim and writes nothing.
fn verify_record(
    dir: &PinnedDir,
    operation: uuid::Uuid,
    source_client: ClientId,
) -> Result<NativeBinding> {
    let binding = match dir.open_entry(Entry::Original)? {
        Some(file) => {
            dir.verify(Entry::Original, &file)?;
            let (binding, _) = read_bound(&file)?;
            anyhow::ensure!(
                binding.role == Role::Original,
                NativeInputError::BindingMismatch(BindingField::Role)
            );
            binding
        },
        None => {
            let (_, marker) = dir
                .read_marker()?
                .ok_or(NativeInputError::MissingWithoutConsumption)?;
            let file = dir
                .open_entry(Entry::Backup)?
                .ok_or(NativeInputError::EntryMissing(Entry::Backup))?;
            dir.verify(Entry::Backup, &file)?;
            let (binding, _) = read_bound(&file)?;
            anyhow::ensure!(
                binding.role == Role::Backup,
                NativeInputError::BindingMismatch(BindingField::Role)
            );
            anyhow::ensure!(
                marker.operation == binding.operation
                    && marker.source_client.get() == binding.source_client.get()
                    && marker.state_sha256 == binding.state_sha256,
                NativeInputError::Unsafe(Entry::Marker, "marker names another record")
            );
            binding
        },
    };
    anyhow::ensure!(
        binding.operation == operation,
        NativeInputError::BindingMismatch(BindingField::Operation)
    );
    anyhow::ensure!(
        binding.source_client.get() == source_client.get(),
        NativeInputError::BindingMismatch(BindingField::SourceClient)
    );
    Ok(binding)
}

/// A read-only view of a record's current attempt, for a process that orders its own
/// authority by #361's attempts without holding any claim: the Linux clipboard publisher
/// (#333) accepts a lease claim or activation only for the current attempt.
///
/// It pins the record directory like [`BoundRecord::adopt`] and verifies the same record. It
/// never takes the directory lock, an entry claim, or writes anything, so it never contends
/// with [`BoundRecord::authorize`] or a live holder.
pub struct AttemptWatch {
    dir: PinnedDir,
    operation: uuid::Uuid,
    source_client: ClientId,
    executables: Executables,
}

impl AttemptWatch {
    pub fn open(path: &Path, operation: uuid::Uuid, source_client: ClientId) -> Result<Self> {
        let dir = PinnedDir::of_original(path)?;
        let binding = verify_record(&dir, operation, source_client)?;
        Ok(Self {
            dir,
            operation,
            source_client,
            executables: binding.executables,
        })
    }

    /// The executables the record binds.
    pub fn executables(&self) -> Executables {
        self.executables
    }

    /// The verified current attempt, or `None` before any attempt was authorized. The attempt
    /// entry is read and checked as every entry reads it, and must name this record.
    pub fn current(&self) -> Result<Option<AttemptTicket>> {
        let Some((_, _, attempt)) = self.dir.read_attempt()? else {
            return Ok(None);
        };
        anyhow::ensure!(
            attempt.operation == self.operation
                && attempt.source_client.get() == self.source_client.get(),
            NativeInputError::Unsafe(Entry::Attempt, "attempt names another record")
        );
        Ok(Some(AttemptTicket {
            direction: attempt.direction,
            sequence: attempt.sequence,
            fingerprint: attempt.grant.fingerprint(),
        }))
    }
}

/// A bound record owned by its launcher between launches.
///
/// A created record cleans up on Drop while it is still launcher-owned: after a failed exec the
/// caller may retry [`Self::exec`] with the same ticket, call [`Self::discard`], or let Drop
/// remove what it verifies. A successful exec replaces the launcher image, so no cleanup runs.
/// An adopted record never cleans up on Drop.
pub struct BoundRecord {
    dir: PinnedDir,
    operation: uuid::Uuid,
    source_client: ClientId,
    executables: Executables,
    owned: bool,
}

impl BoundRecord {
    pub fn create(
        paths: &RuntimePaths,
        operation: uuid::Uuid,
        source_client: ClientId,
        executables: Executables,
        state: &impl Serialize,
    ) -> Result<Self> {
        yinz_runtime::shared::ensure_secure_dir(paths.tmp_dir())
            .context("prepare native resume temporary root")?;
        Self::create_in(
            paths.tmp_dir(),
            operation,
            source_client,
            executables,
            state,
        )
    }

    /// Create the record in a fresh `.yr-*` 0700 directory under `root`, which must be owned by
    /// this user and not group- or world-writable.
    pub fn create_in(
        root: &Path,
        operation: uuid::Uuid,
        source_client: ClientId,
        executables: Executables,
        state: &impl Serialize,
    ) -> Result<Self> {
        anyhow::ensure!(
            !operation.is_nil() && source_client.get() > 0,
            "invalid native resume operation or original client"
        );
        let state = serde_json::to_string(state).context("serialize native resume state")?;
        let state_sha256 = state_digest(state.as_bytes());
        let state = RawValue::from_string(state).context("frame native resume state")?;
        let record = Self {
            dir: PinnedDir::open(&create_private_dir(root)?)?,
            operation,
            source_client,
            executables,
            owned: true,
        };
        for role in [Role::Original, Role::Backup] {
            let body = serde_json::to_vec(&BoundEnvelope {
                kind: "native".into(),
                version: BOUND_RECORD_VERSION,
                binding: NativeBinding {
                    operation,
                    source_client,
                    role,
                    executables,
                    state_sha256: state_sha256.clone(),
                },
                state: &state,
            })
            .context("encode bound native resume record")?;
            if body.len() > MAX_RESUME_BYTES {
                return Err(RecordTooLarge.into());
            }
            record.dir.create_entry(role.entry(), &body)?;
        }
        record.dir.sync()?;
        Ok(record)
    }

    /// Re-open an existing record for a recovery launcher. Requires the original, or a bound
    /// consumption marker plus the backup, for this operation and client. Takes no claim, so it
    /// never blocks a live holder.
    pub fn adopt(path: &Path, operation: uuid::Uuid, source_client: ClientId) -> Result<Self> {
        let dir = PinnedDir::of_original(path)?;
        let binding = verify_record(&dir, operation, source_client)?;
        Ok(Self {
            dir,
            operation,
            source_client,
            executables: binding.executables,
            owned: false,
        })
    }

    /// The original's path, which every launch names, even after it has been consumed.
    pub fn path(&self) -> PathBuf {
        self.dir.path(Entry::Original)
    }

    pub fn executables(&self) -> Executables {
        self.executables
    }

    /// Authorize the next attempt with `grant`. Replaces the attempt entry atomically with
    /// sequence + 1, which also revokes any live holder's authority. The original and backup are
    /// untouched. A grant from the same destination as the current attempt must not be older
    /// than its grant. Generations are counted per destination server, so a grant from another
    /// destination (or a restarted server) is not compared.
    pub fn authorize(
        &mut self,
        direction: Direction,
        grant: &update_client::NativeClaim,
    ) -> Result<AttemptTicket> {
        let lock: File = openat(
            &self.dir.parent,
            ".",
            OFlag::O_RDONLY | OFlag::O_DIRECTORY | OFlag::O_CLOEXEC,
            Mode::empty(),
        )
        .context("open native resume directory lock")?
        .into();
        let _lock = match Flock::lock(lock, FlockArg::LockExclusiveNonblock) {
            Ok(lock) => lock,
            Err((_, Errno::EWOULDBLOCK)) => return Err(NativeInputError::AuthorizeBusy.into()),
            Err((_, error)) => return Err(error).context("lock native resume directory"),
        };
        let sequence = match self.dir.read_attempt()? {
            None => 1,
            Some((_, _, previous)) => {
                anyhow::ensure!(
                    previous.operation == self.operation
                        && previous.source_client.get() == self.source_client.get(),
                    NativeInputError::Unsafe(Entry::Attempt, "attempt names another record")
                );
                anyhow::ensure!(
                    previous.grant.destination != grant.destination
                        || grant.generation >= previous.grant.generation,
                    NativeInputError::OlderGeneration
                );
                previous
                    .sequence
                    .checked_add(1)
                    .context("native resume attempt sequence overflow")?
            },
        };
        if let Some(stale) = self.dir.open_entry(Entry::Staging)? {
            // Left by a launcher that crashed between create and rename.
            self.dir.unlink(Entry::Staging, &stale)?;
        }
        let record = AttemptRecord {
            kind: ATTEMPT_KIND.into(),
            version: ATTEMPT_RECORD_VERSION,
            operation: self.operation,
            source_client: self.source_client,
            direction,
            sequence,
            grant: grant.clone(),
        };
        let bytes = serde_json::to_vec(&record).context("encode native resume attempt")?;
        self.dir.create_entry(Entry::Staging, &bytes)?;
        renameat(
            &self.dir.parent,
            STAGING_FILE,
            &self.dir.parent,
            ATTEMPT_FILE,
        )
        .context("publish native resume attempt")?;
        self.dir.sync()?;
        Ok(AttemptTicket {
            direction,
            sequence,
            fingerprint: grant.fingerprint(),
        })
    }

    /// Wait until no holder claims the original or the backup, or `deadline` passes. A launcher
    /// that authorized a newer attempt calls this before exec, so a superseded holder that
    /// observes its fence has released before the new image claims (#257). Probing takes each
    /// lock only momentarily and changes nothing on disk. Fails with
    /// [`NativeInputError::Busy`] while a holder still claims an entry at the deadline.
    pub fn wait_unclaimed(&self, deadline: std::time::Instant) -> Result<()> {
        loop {
            let busy = [Entry::Original, Entry::Backup]
                .into_iter()
                .find_map(|entry| match self.dir.claim(entry) {
                    Err(NativeInputError::Busy(entry)) => Some(entry),
                    _ => None,
                });
            let Some(entry) = busy else {
                return Ok(());
            };
            if std::time::Instant::now() >= deadline {
                return Err(NativeInputError::Busy(entry).into());
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    /// Exec the pinned executable for `ticket`. Returns only on failure, and the record stays
    /// owned by this launcher: nothing is unlinked, so the caller may retry with the same
    /// ticket or discard the record.
    pub fn exec(&self, executable: &PinnedExecutable, ticket: &AttemptTicket) -> anyhow::Error {
        let checked = (|| -> Result<()> {
            let now = ExecutableIdentity::of_path(&executable.path)?;
            anyhow::ensure!(
                now == executable.identity && now == self.executables.get(ticket.direction),
                NativeInputError::IdentityMismatch
            );
            let (_, _, attempt) = self
                .dir
                .read_attempt()?
                .ok_or(NativeInputError::EntryMissing(Entry::Attempt))?;
            anyhow::ensure!(
                attempt.sequence == ticket.sequence
                    && attempt.direction == ticket.direction
                    && attempt.grant.fingerprint() == ticket.fingerprint,
                NativeInputError::StaleAttempt
            );
            Ok(())
        })();
        if let Err(error) = checked {
            return error.context("refuse native resume exec");
        }
        let error = Command::new(&executable.path)
            .arg(RESUME_ARG)
            .arg(self.path())
            .args(ticket.entry_args())
            .exec();
        anyhow::Error::new(NativeInputError::ExecFailed(
            error.raw_os_error().unwrap_or(0),
        ))
        .context("exec pinned native resume executable")
    }

    /// Remove every verified entry and the directory, keeping anything replaced or claimed.
    pub fn discard(mut self) -> CleanupOutcome {
        self.owned = false;
        cleanup(&self.dir, &[])
    }

    /// Give up cleanup ownership, for example once another launcher process owns the record.
    pub fn hand_off(mut self) -> PathBuf {
        self.owned = false;
        self.path()
    }
}

impl Drop for BoundRecord {
    fn drop(&mut self) {
        if self.owned {
            let _ = cleanup(&self.dir, &[]);
        }
    }
}

/// Remove an unclaimed record after a failed or abandoned launch, or finish a partial retire.
/// Fails with [`NativeInputError::Busy`] while the original or backup is claimed. A wholly
/// absent directory reports every entry `Absent`; that is a cleanup result, never a claim.
pub fn discard_unclaimed(path: &Path) -> Result<CleanupOutcome> {
    let directory = path.parent().context("missing native resume directory")?;
    if matches!(std::fs::symlink_metadata(directory), Err(error) if error.kind() == std::io::ErrorKind::NotFound)
    {
        return Ok(CleanupOutcome::absent());
    }
    let dir = PinnedDir::of_original(path)?;
    // A live claim refuses the whole discard. Other refusals are reported per entry below.
    let claim = |entry| match dir.claim(entry) {
        Err(NativeInputError::Busy(entry)) => Err(NativeInputError::Busy(entry)),
        result => Ok(result.ok().flatten()),
    };
    let original = claim(Entry::Original)?;
    let backup = claim(Entry::Backup)?;
    let held: Vec<&Claimed> = original.iter().chain(backup.iter()).collect();
    Ok(cleanup(&dir, &held))
}

/// Whether the record at `path` still holds input a newer attempt can admit for `operation`
/// and `source_client`: the original, or a bound consumption marker plus the backup. This is
/// durable on-disk state, so the answer does not depend on whether a holder claims the record
/// right now.
///
/// `Ok(false)` when the directory is gone or holds nothing recoverable, for example a partial
/// retire that already removed the backup. Like [`AttemptWatch`], it pins the directory but
/// takes no directory lock or entry claim and writes nothing, so it never disturbs a live
/// holder or an authorize. Any other verification failure (a replaced directory, rebound
/// entries, a record naming another operation or client) is an error.
pub fn record_recoverable(
    path: &Path,
    operation: uuid::Uuid,
    source_client: ClientId,
) -> Result<bool> {
    let directory = path.parent().context("missing native resume directory")?;
    if matches!(std::fs::symlink_metadata(directory), Err(error) if error.kind() == std::io::ErrorKind::NotFound)
    {
        return Ok(false);
    }
    let dir = PinnedDir::of_original(path)?;
    match verify_record(&dir, operation, source_client) {
        Ok(_) => Ok(true),
        Err(error) => match input_error(&error) {
            Some(
                NativeInputError::EntryMissing(_) | NativeInputError::MissingWithoutConsumption,
            ) => Ok(false),
            _ => Err(error),
        },
    }
}

/// An executable file pinned by an open descriptor, so its identity cannot be reused while a
/// launcher checks and execs it.
pub struct PinnedExecutable {
    path: PathBuf,
    identity: ExecutableIdentity,
    _file: File,
}

impl PinnedExecutable {
    pub fn open(path: &Path) -> Result<Self> {
        let file = File::open(path).context("open native resume executable")?;
        let metadata = file
            .metadata()
            .context("inspect native resume executable")?;
        anyhow::ensure!(metadata.is_file(), "native resume executable is not a file");
        Ok(Self {
            path: path.to_owned(),
            identity: ExecutableIdentity::from_metadata(&metadata),
            _file: file,
        })
    }

    pub fn identity(&self) -> ExecutableIdentity {
        self.identity
    }

    /// Run the executable's support probe and require this build's exact report, then require
    /// that the identity did not change during the probe. Call before [`BoundRecord::exec`]:
    /// older executables ignore the leased argv and would misread a bound record.
    /// A mismatch is the typed [`NativeInputError::UnsupportedExecutable`], carrying the probe's
    /// exit status and bounded output.
    pub fn check_support(&self) -> Result<()> {
        self.exact_probe(
            NATIVE_INPUT_SUPPORT_ARG,
            &support_report(true)?,
            NativeInputError::UnsupportedExecutable,
        )
    }

    /// Run the executable's clipboard publisher lease probe and require this build's exact
    /// report, then the unchanged identity. A launcher that carries a publisher lease calls it
    /// for both the forward and the rollback image before it releases the publisher. A
    /// mismatch is the typed [`NativeInputError::UnsupportedPublisher`]. The input probe of
    /// [`Self::check_support`] is unchanged, so lease-free launches of images without the
    /// publisher lease keep working.
    pub fn check_publisher_lease_support(&self) -> Result<()> {
        self.exact_probe(
            NATIVE_CLIPBOARD_PUBLISHER_SUPPORT_ARG,
            &publisher_support_report(true)?,
            NativeInputError::UnsupportedPublisher,
        )
    }

    /// Run the executable's remote-target probe and require this build's exact report, then
    /// the unchanged identity. A remote window's launcher calls it for the forward image before
    /// exec (#260): an image without it would refuse the record after the window detached. A
    /// mismatch is the typed [`NativeInputError::UnsupportedRemoteTarget`]. The input probe of
    /// [`Self::check_support`] is unchanged, so local launches keep working.
    pub fn check_remote_target_support(&self) -> Result<()> {
        self.exact_probe(
            NATIVE_REMOTE_TARGET_SUPPORT_ARG,
            &remote_target_support_report(true)?,
            NativeInputError::UnsupportedRemoteTarget,
        )
    }

    /// Run `self --<arg>` with stdin null, require success and byte-exact `expected` stdout,
    /// then re-check the pinned identity.
    fn exact_probe(
        &self,
        arg: &str,
        expected: &str,
        refusal: fn(ProbeReport) -> NativeInputError,
    ) -> Result<()> {
        let output = run_probe(&self.path, arg)?;
        let expected = format!("{expected}\n");
        anyhow::ensure!(
            output.status.success() && output.stdout == expected.as_bytes(),
            refusal(ProbeReport::of(&output))
        );
        anyhow::ensure!(
            ExecutableIdentity::of_path(&self.path)? == self.identity,
            NativeInputError::IdentityMismatch
        );
        Ok(())
    }
}

/// Run a support probe with stdin null, keeping at most [`PROBE_OUTPUT_LIMIT`] + 1 bytes of
/// each output stream. The rest is drained and discarded, so a chatty probe cannot grow the
/// launcher's memory, and the extra byte still marks the report as truncated.
fn run_probe(path: &Path, arg: &str) -> Result<std::process::Output> {
    use std::io::Read;
    let mut child = Command::new(path)
        .arg(arg)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("probe native resume support")?;
    let bounded = |pipe: Option<Box<dyn Read + Send>>| {
        std::thread::spawn(move || {
            let mut kept = Vec::new();
            if let Some(mut pipe) = pipe {
                let _ = (&mut pipe)
                    .take(PROBE_OUTPUT_LIMIT as u64 + 1)
                    .read_to_end(&mut kept);
                let _ = std::io::copy(&mut pipe, &mut std::io::sink());
            }
            kept
        })
    };
    let stdout = bounded(
        child
            .stdout
            .take()
            .map(|pipe| Box::new(pipe) as Box<dyn Read + Send>),
    );
    let stderr = bounded(
        child
            .stderr
            .take()
            .map(|pipe| Box::new(pipe) as Box<dyn Read + Send>),
    );
    let status = child
        .wait()
        .context("wait for native resume support probe")?;
    Ok(std::process::Output {
        status,
        stdout: stdout
            .join()
            .map_err(|_| anyhow!("native resume probe reader panicked"))?,
        stderr: stderr
            .join()
            .map_err(|_| anyhow!("native resume probe reader panicked"))?,
    })
}

/// A verified bound input handed to the leased entry's callback.
///
/// It holds the claimed original and backup, or only the backup once the original was consumed.
/// Dropping the input releases every claim without consuming anything.
pub struct NativeInput(Box<BoundInput>);

struct BoundInput {
    dir: PinnedDir,
    ticket: AttemptTicket,
    grant: update_client::NativeClaim,
    _attempt: File,
    attempt_id: FileId,
    binding: NativeBinding,
    selected: Claimed,
    backup: Option<Claimed>,
}

/// The claims an input or admission held when it relinquished them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Relinquished {
    /// The admitted role.
    pub role: Role,
}

impl NativeInput {
    /// The selected entry's binding.
    pub fn binding(&self) -> &NativeBinding {
        &self.0.binding
    }

    pub fn attempt(&self) -> &AttemptTicket {
        &self.0.ticket
    }

    /// The full destination grant from the private attempt entry, for admission.
    pub fn grant(&self) -> &update_client::NativeClaim {
        &self.0.grant
    }

    pub fn role(&self) -> Role {
        self.0.binding.role
    }

    /// The original's path, which every launch names, even after it has been consumed. A
    /// successor that falls back to an ordinary attachment adopts the record from here.
    pub fn path(&self) -> PathBuf {
        self.0.dir.path(Entry::Original)
    }

    /// Re-verify the claimed entry and decode its state.
    pub fn decode<T: DeserializeOwned>(&self) -> Result<T> {
        let input = &self.0;
        input
            .dir
            .verify(input.selected.entry, &input.selected.file)?;
        let (binding, bytes) = read_bound(&input.selected.file)?;
        anyhow::ensure!(
            binding == input.binding,
            NativeInputError::EntryRebound(input.selected.entry)
        );
        let envelope: BoundEnvelope<'_> = serde_json::from_slice(&bytes)
            .map_err(|_| anyhow!("invalid bound native resume record"))?;
        serde_json::from_str(envelope.state.get())
            .map_err(|_| anyhow!("invalid native client resume state"))
    }

    /// False once a launcher authorized a newer attempt. A live holder must then relinquish.
    pub fn authority_current(&self) -> Result<bool> {
        self.0.dir.attempt_is(self.0.attempt_id)
    }

    /// Release every claim without consuming anything.
    pub fn relinquish(self) -> Relinquished {
        Relinquished { role: self.role() }
    }

    /// Consume the verified input after the caller's typed validation.
    ///
    /// For the original: write and sync the consumption marker, then unlink the original through
    /// the verified entry and sync the directory. If a marker already exists for this exact
    /// original inode (a crash or lost reply between the two steps), finish the unlink. When that
    /// marker names an older attempt, it is first republished under this attempt, so this
    /// attempt's own relaunch is refused as [`NativeInputError::AlreadyConsumedByAttempt`]
    /// instead of being handed the backup. The returned admission keeps the backup claimed. For
    /// the backup nothing changes on disk.
    pub fn consume(self) -> Result<Admitted> {
        let BoundInput {
            dir,
            ticket,
            grant: _,
            _attempt,
            attempt_id,
            binding,
            selected,
            backup,
        } = *self.0;
        let backup = match backup {
            None => {
                dir.verify(Entry::Backup, &selected.file)?;
                selected
            },
            Some(backup) => {
                let original = dir.verify(Entry::Original, &selected.file)?;
                let marker = ConsumedMarker {
                    kind: MARKER_KIND.into(),
                    version: MARKER_RECORD_VERSION,
                    operation: binding.operation,
                    source_client: binding.source_client,
                    direction: ticket.direction,
                    sequence: ticket.sequence,
                    grant_fingerprint: ticket.fingerprint.clone(),
                    original,
                    state_sha256: binding.state_sha256.clone(),
                };
                let bytes = serde_json::to_vec(&marker)
                    .context("encode native resume consumption marker")?;
                match dir.read_marker()? {
                    Some((_, recorded)) => {
                        anyhow::ensure!(
                            recorded.operation == binding.operation
                                && recorded.source_client.get() == binding.source_client.get()
                                && recorded.state_sha256 == binding.state_sha256
                                && recorded.original == original,
                            NativeInputError::EntryRebound(Entry::Original)
                        );
                        if (recorded.sequence, &recorded.grant_fingerprint)
                            != (ticket.sequence, &ticket.fingerprint)
                        {
                            dir.replace_marker(&bytes)?;
                        }
                    },
                    None => {
                        dir.create_entry(Entry::Marker, &bytes)?;
                        dir.sync()?;
                    },
                }
                #[cfg(feature = "attachment-test-support")]
                test_hooks::consume_interrupted();
                dir.unlink(Entry::Original, &selected.file)?;
                dir.sync()?;
                drop(selected);
                backup
            },
        };
        let consumed = binding.role;
        Ok(Admitted {
            dir,
            ticket,
            _attempt,
            attempt_id,
            consumed,
            backup,
        })
    }
}

/// A consumed input. Keeps the backup claimed through the recovery window until it is retired
/// after activation or relinquished.
pub struct Admitted {
    dir: PinnedDir,
    ticket: AttemptTicket,
    _attempt: File,
    attempt_id: FileId,
    consumed: Role,
    backup: Claimed,
}

impl Admitted {
    /// Which input was admitted.
    pub fn consumed(&self) -> Role {
        self.consumed
    }

    pub fn attempt(&self) -> &AttemptTicket {
        &self.ticket
    }

    /// False once a launcher authorized a newer attempt. The holder must then relinquish.
    pub fn authority_current(&self) -> Result<bool> {
        self.dir.attempt_is(self.attempt_id)
    }

    /// Release the backup claim without removing anything.
    pub fn relinquish(self) -> Relinquished {
        Relinquished { role: Role::Backup }
    }

    /// After activation: remove the verified backup, then the marker, then the attempt entry,
    /// then the directory, reporting each. [`discard_unclaimed`] finishes a partial retire.
    pub fn retire(self) -> RetireOutcome {
        cleanup(&self.dir, &[&self.backup])
    }
}

/// Claim a bound input for the leased entry. See the module documentation for the order of
/// checks; every refusal leaves the record untouched.
pub fn open_input(path: &Path, expected: &AttemptTicket) -> Result<NativeInput> {
    let dir = PinnedDir::of_original(path)?;
    let (attempt_file, attempt_id, attempt) = dir
        .read_attempt()?
        .ok_or(NativeInputError::EntryMissing(Entry::Attempt))?;
    anyhow::ensure!(
        attempt.sequence == expected.sequence
            && attempt.grant.fingerprint() == expected.fingerprint,
        NativeInputError::StaleAttempt
    );
    anyhow::ensure!(
        attempt.direction == expected.direction,
        NativeInputError::BindingMismatch(BindingField::Direction)
    );
    let running = ExecutableIdentity::current()?;
    let check = |binding: &NativeBinding, role: Role| -> Checked<()> {
        let mismatch = if binding.operation != attempt.operation {
            Some(BindingField::Operation)
        } else if binding.source_client.get() != attempt.source_client.get() {
            Some(BindingField::SourceClient)
        } else if binding.role != role {
            Some(BindingField::Role)
        } else if binding.executables.get(attempt.direction) != running {
            Some(BindingField::Executable)
        } else {
            None
        };
        mismatch.map_or(Ok(()), |field| {
            Err(NativeInputError::BindingMismatch(field))
        })
    };
    let (selected, binding, backup) = match dir.claim(Entry::Original)? {
        Some(original) => {
            let (binding, _) = read_bound(&original.file)?;
            check(&binding, Role::Original)?;
            let backup = dir
                .claim(Entry::Backup)?
                .ok_or(NativeInputError::EntryMissing(Entry::Backup))?;
            let (backup_binding, _) = read_bound(&backup.file)?;
            check(&backup_binding, Role::Backup)?;
            anyhow::ensure!(
                backup_binding.executables == binding.executables,
                NativeInputError::BindingMismatch(BindingField::Executable)
            );
            anyhow::ensure!(
                backup_binding.state_sha256 == binding.state_sha256,
                NativeInputError::BindingMismatch(BindingField::StateDigest)
            );
            (original, binding, Some(backup))
        },
        None => {
            let (_, marker) = dir
                .read_marker()?
                .ok_or(NativeInputError::MissingWithoutConsumption)?;
            anyhow::ensure!(
                marker.operation == attempt.operation
                    && marker.source_client.get() == attempt.source_client.get(),
                NativeInputError::Unsafe(Entry::Marker, "marker names another record")
            );
            match marker.sequence.cmp(&expected.sequence) {
                std::cmp::Ordering::Less => {},
                std::cmp::Ordering::Equal => bail!(NativeInputError::AlreadyConsumedByAttempt),
                std::cmp::Ordering::Greater => bail!(NativeInputError::StaleAttempt),
            }
            let backup = dir
                .claim(Entry::Backup)?
                .ok_or(NativeInputError::EntryMissing(Entry::Backup))?;
            let (binding, _) = read_bound(&backup.file)?;
            check(&binding, Role::Backup)?;
            anyhow::ensure!(
                binding.state_sha256 == marker.state_sha256,
                NativeInputError::BindingMismatch(BindingField::StateDigest)
            );
            (backup, binding, None)
        },
    };
    anyhow::ensure!(dir.attempt_is(attempt_id)?, NativeInputError::StaleAttempt);
    Ok(NativeInput(Box::new(BoundInput {
        dir,
        ticket: expected.clone(),
        grant: attempt.grant,
        _attempt: attempt_file,
        attempt_id,
        binding,
        selected,
        backup,
    })))
}

/// Test-only ordering points of the bound input (#428). Compiled only with
/// `attachment-test-support`, which release builds never enable, and armed only by an explicit
/// call from test or fixture code: no environment variable or argument arms them.
#[cfg(feature = "attachment-test-support")]
pub mod test_hooks {
    static CONSUME_INTERRUPTION: std::sync::Mutex<Option<fn()>> = std::sync::Mutex::new(None);

    /// Run `interrupt` inside [`super::NativeInput::consume`] after the consumption marker was
    /// written and synced and before the original is unlinked, as a crash or lost reply
    /// between the two steps would. A real-process fixture aborts there.
    pub fn set_consume_interruption(interrupt: fn()) {
        *CONSUME_INTERRUPTION
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Some(interrupt);
    }

    pub(super) fn consume_interrupted() {
        let interrupt = *CONSUME_INTERRUPTION
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if let Some(interrupt) = interrupt {
            interrupt();
        }
    }
}

#[cfg(test)]
#[path = "../../unit/native_input.rs"]
mod tests;

#[cfg(all(test, target_os = "linux"))]
#[path = "../../unit/native_input_real.rs"]
mod real;
