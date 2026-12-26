//! Stable discovery paths for update coordinators shared by clients and servers.
use crate::errors::prelude::*;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

/// Joining an operation must never silently change the user's artifact source.
pub fn ensure_matching_mode(
    source_build: bool,
    channel: yinz_types::session_update::ReleaseChannel,
    requested_source_build: bool,
    requested_channel: yinz_types::session_update::ReleaseChannel,
) -> Result<()> {
    use yinz_types::session_update::ReleaseChannel;
    let mode = match (source_build, channel) {
        (true, _) => "local source",
        (false, ReleaseChannel::Stable) => "stable",
        (false, ReleaseChannel::Prerelease) => "prerelease",
    };
    anyhow::ensure!(
        source_build == requested_source_build && channel == requested_channel,
        "a {mode} update is already in progress; cancel it first (or finish recovery if terminal transfer has begun)"
    );
    Ok(())
}

pub fn canonical_socket(socket: &Path) -> Result<PathBuf> {
    Ok(socket
        .parent()
        .context("session socket has no parent")?
        .canonicalize()
        .context("resolve session socket directory")?
        .join(socket.file_name().context("session socket has no name")?))
}

pub fn record(data_dir: &Path, socket: &Path) -> Result<PathBuf> {
    let digest = Sha256::digest(canonical_socket(socket)?.as_os_str().as_encoded_bytes());
    let key: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    Ok(data_dir.join("updates").join(format!("session-{key}.json")))
}
pub fn read_active(data_dir: &Path, socket: &Path) -> Result<Option<serde_json::Value>> {
    let path = record(data_dir, socket)?;
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).context("read active update operation"),
    };
    let operation: String =
        serde_json::from_slice(&bytes).context("decode active update operation")?;
    uuid::Uuid::parse_str(&operation).context("invalid active update operation")?;
    read_journal(&data_dir.join("updates").join(operation)).map(Some)
}

/// The endpoint that keys the unfinished update of the session at `socket`, or `socket` itself,
/// which keys its next one.
pub fn recorded_socket(data_dir: &Path, socket: &Path) -> Result<PathBuf> {
    match unfinished_update(data_dir, socket)? {
        Some((started_as, _)) => Ok(started_as),
        None => canonical_socket(socket),
    }
}

/// The unfinished update of the session at `socket`, with the endpoint that keys it. That is
/// `socket`, unless the session took this name while its update was staged: the update keeps the
/// name it started under.
pub fn unfinished_update(
    data_dir: &Path,
    socket: &Path,
) -> Result<Option<(PathBuf, serde_json::Value)>> {
    let socket = canonical_socket(socket)?;
    if let Some(journal) = read_active(data_dir, &socket)?.filter(|journal| !finished(journal)) {
        return Ok(Some((socket, journal)));
    }
    Ok(updates_moved_to(data_dir, &socket)?
        .into_iter()
        .find(|(_, journal)| !finished(journal)))
}

/// The update to show or recover for the session at `socket`, with the endpoint that keys it:
/// the unfinished one, or the last to finish. A new update must not be keyed by that endpoint,
/// which another session can have taken since.
pub fn latest_update(
    data_dir: &Path,
    socket: &Path,
) -> Result<Option<(PathBuf, serde_json::Value)>> {
    if let Some(unfinished) = unfinished_update(data_dir, socket)? {
        return Ok(Some(unfinished));
    }
    let socket = canonical_socket(socket)?;
    let mut updates = updates_moved_to(data_dir, &socket)?;
    updates.extend(read_active(data_dir, &socket)?.map(|journal| (socket, journal)));
    Ok(updates.into_iter().max_by_key(|(_, journal)| {
        // Journals of older versions do not say when they finished.
        journal["finished_at"].as_u64().or_else(|| {
            file_time(
                &data_dir
                    .join("updates")
                    .join(journal["operation"].as_str()?)
                    .join("journal.json"),
            )
        })
    }))
}

/// Every finished update of the session at `socket`, under the name that it started with or the one
/// that it had last. [`latest_update`] is only one of them, and an earlier one can still be owed
/// something.
pub fn finished_updates(data_dir: &Path, socket: &Path) -> Result<Vec<serde_json::Value>> {
    let socket = canonical_socket(socket)?;
    let mut updates = recorded_updates(data_dir, |started_as, last_at| {
        started_as == socket || last_at == Some(&socket)
    })?;
    updates.retain(|(_, journal)| finished(journal));
    Ok(updates.into_iter().map(|(_, journal)| journal).collect())
}

/// `time` as a journal records it, in milliseconds since the Unix epoch.
pub fn epoch_millis(time: std::time::SystemTime) -> Option<u64> {
    let since = time.duration_since(std::time::UNIX_EPOCH).ok()?;
    since.as_millis().try_into().ok()
}

/// When the file at `path` was last written, as a journal records times.
pub fn file_time(path: &Path) -> Option<u64> {
    epoch_millis(std::fs::metadata(path).ok()?.modified().ok()?)
}

fn finished(journal: &serde_json::Value) -> bool {
    matches!(journal["phase"].as_str(), Some("Complete" | "Failed"))
}

/// Every recorded update whose session was last known at `socket`, with the endpoint that it
/// started at.
fn updates_moved_to(data_dir: &Path, socket: &Path) -> Result<Vec<(PathBuf, serde_json::Value)>> {
    recorded_updates(data_dir, |_, last_at| last_at == Some(socket))
}

/// Every recorded update that `wanted` selects by the endpoint that it started at and the one
/// where its session was last known, with the former.
fn recorded_updates(
    data_dir: &Path,
    wanted: impl Fn(&Path, Option<&Path>) -> bool,
) -> Result<Vec<(PathBuf, serde_json::Value)>> {
    let entries = match std::fs::read_dir(data_dir.join("updates")) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error).context("read recorded updates"),
    };
    let mut updates = Vec::new();
    for entry in entries {
        // Another session's journal that cannot be read must not hide this session's own.
        let Ok(journal) = read_journal(&entry.context("read recorded update")?.path()) else {
            continue;
        };
        let Some(started_as) = journal["source_socket"].as_str().map(PathBuf::from) else {
            continue;
        };
        let last_at = journal["source"]["session"]
            .as_str()
            .map(|session| started_as.with_file_name(session));
        if wanted(&started_as, last_at.as_deref()) {
            updates.push((started_as, journal));
        }
    }
    Ok(updates)
}

pub fn read_journal(directory: &Path) -> Result<serde_json::Value> {
    let mut value: serde_json::Value = serde_json::from_slice(
        &std::fs::read(directory.join("journal.json")).context("read update journal")?,
    )
    .context("decode update journal")?;
    // Cancellation is a historical failure outcome, including in status replies.
    if value["phase"] == "Cancelled" {
        value["phase"] = "Failed".into();
    }
    Ok(value)
}

/// Hash the image executing in this process, even after its installed path is replaced.
/// Call from an update worker, never from a client render callback.
pub fn running_executable_digest() -> Result<String> {
    #[cfg(target_os = "linux")]
    {
        use std::io::Read;
        static DIGEST: std::sync::OnceLock<String> = std::sync::OnceLock::new();
        if let Some(digest) = DIGEST.get() {
            return Ok(digest.clone());
        }
        // current_exe() resolves the install path, which may already point to the
        // next generation. Linux's process-image link retains the actual inode.
        let mut file =
            std::fs::File::open("/proc/self/exe").context("open running executable image")?;
        let mut hash = Sha256::new();
        let mut buffer = [0u8; 65536];
        loop {
            let size = file
                .read(&mut buffer)
                .context("hash running executable image")?;
            if size == 0 {
                break;
            }
            hash.update(&buffer[..size]);
        }
        let digest: String = hash
            .finalize()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        let _ = DIGEST.set(digest.clone());
        Ok(digest)
    }
    #[cfg(not(target_os = "linux"))]
    {
        bail!("source-update image identity is supported only on Linux")
    }
}

/// Read the coordinator's existing durable role record without joining or locking its work.
#[derive(serde::Deserialize)]
pub struct ForwardUpdateEvidence {
    format: u32,
    operation: String,
    source_socket: PathBuf,
    pub replacement_socket: PathBuf,
    source: SourceRole,
    replacement_identity: yinz_types::session_update::ServerIdentity,
    recovery_source_identity: Option<yinz_types::session_update::ServerIdentity>,
    #[serde(default)]
    source_restored: bool,
    pub handoff_committed: bool,
    migration: FrozenSource,
    pub mapping: Option<yinz_types::session_migration::SessionMigrationMap>,
}

#[derive(serde::Deserialize)]
struct SourceRole {
    #[serde(flatten)]
    identity: yinz_types::session_update::ServerIdentity,
    session: String,
}

#[derive(serde::Deserialize)]
struct FrozenSource {
    instance_id: String,
}

impl ForwardUpdateEvidence {
    /// Where the replacement serves the session. The record is keyed by the name that the
    /// session had when its update started, and it can have been renamed before the transfer.
    pub fn public_socket(&self) -> PathBuf {
        self.source_socket.with_file_name(&self.source.session)
    }

    pub fn read(
        data_dir: &Path,
        operation: &str,
        identity: &yinz_types::session_update::ServerIdentity,
        source_instance: &str,
    ) -> Result<Self> {
        use std::io::Read;
        use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};

        const MAX_ROLE_BYTES: u64 = 16 * 1024 * 1024;
        uuid::Uuid::parse_str(operation).context("invalid update operation")?;
        let directory = data_dir.join("updates").join(operation);
        let metadata = std::fs::symlink_metadata(&directory).context("inspect update directory")?;
        let uid = nix::unistd::geteuid().as_raw();
        anyhow::ensure!(
            metadata.is_dir()
                && metadata.uid() == uid
                && metadata.permissions().mode() & 0o077 == 0,
            "update operation directory is not private"
        );
        let file = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(directory.join("journal.json"))
            .context("open update role record")?;
        let metadata = file.metadata().context("inspect update role record")?;
        anyhow::ensure!(
            metadata.is_file() && metadata.uid() == uid && metadata.len() <= MAX_ROLE_BYTES,
            "update role record is not a bounded private file"
        );
        let mut contents = Vec::new();
        file.take(MAX_ROLE_BYTES + 1)
            .read_to_end(&mut contents)
            .context("read update role record")?;
        anyhow::ensure!(
            contents.len() as u64 <= MAX_ROLE_BYTES,
            "update role record exceeded its limit"
        );
        let evidence: Self =
            serde_json::from_slice(&contents).context("decode update role record")?;
        anyhow::ensure!(
            evidence.format == 1
                && evidence.operation == operation
                && &evidence.source.identity != identity
                && &evidence.replacement_identity == identity
                && evidence.recovery_source_identity.as_ref() != Some(identity)
                && !evidence.source_restored
                && evidence.migration.instance_id == source_instance,
            "update role record does not identify this forward destination"
        );
        Ok(evidence)
    }
}
