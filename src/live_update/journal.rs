use super::*;
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File, OpenOptions},
    io::Write,
    path::PathBuf,
};
use yinz_types::session_migration::ProcessIncarnation;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Phase {
    Discover,
    Prepare,
    Quiesce,
    Transfer,
    Reconnect,
    Commit,
    Complete,
    Recovering,
    RecoveryRequired,
    #[serde(alias = "Cancelled")]
    Failed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Route {
    Server,
    Client(yinz_types::data::ClientId),
    Remote {
        host: String,
        helper: PathBuf,
        directory: PathBuf,
    },
}

/// Recorded before and after each request. Keep the format-1 spellings stable.
/// An unknown state cannot safely be treated as an unpublished installation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ParticipantState {
    Inventoried,
    Preparing,
    Prepared,
    Publishing,
    Published,
    Committed,
    RolledBack,
}

impl ParticipantState {
    /// The prepare request is recorded before contacting the participant.
    /// Only an unconfirmed prepare might never have staged anything.
    pub(super) fn prepare_unconfirmed(self) -> bool {
        self == Self::Preparing
    }

    pub(super) fn rollback_complete(self) -> bool {
        match self {
            Self::Inventoried | Self::RolledBack => true,
            Self::Preparing
            | Self::Prepared
            | Self::Publishing
            | Self::Published
            | Self::Committed => false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Participant {
    pub installation: Installation,
    pub route: Route,
    pub state: ParticipantState,
}

impl Participant {
    /// The host of this installation, for the user.
    pub(super) fn place(&self) -> String {
        match &self.route {
            Route::Remote { host, .. } => format!("SSH host {host}"),
            Route::Client(_) | Route::Server => self.installation.host.clone(),
        }
    }

    /// Whether this installation was never asked to publish. The request is recorded first, so
    /// nothing in the installation can have changed.
    pub fn unpublished(&self) -> bool {
        use ParticipantState::*;
        match self.state {
            Inventoried | Preparing | Prepared => true,
            Publishing | Published | Committed | RolledBack => false,
        }
    }
}

pub(super) fn same_installation(a: &Installation, b: &Installation) -> bool {
    a.host == b.host && a.executable == b.executable && a.data_dir == b.data_dir
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemoteHelper {
    pub host: String,
    pub directory: PathBuf,
    pub cleaned: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Journal {
    pub format: u32,
    #[serde(default)]
    pub channel: yinz_types::session_update::ReleaseChannel,
    #[serde(default)]
    pub source_build: bool,
    pub operation: String,
    pub phase: Phase,
    /// When the update reached Complete or Failed, in milliseconds since the Unix epoch. The
    /// journal can be written again long after that, so its file time does not tell.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<u64>,
    pub source_socket: PathBuf,
    pub replacement_socket: PathBuf,
    pub source: Option<yinz_types::session_update::Inventory>,
    #[serde(default)]
    pub replacement: Option<yinz_types::session_update::Inventory>,
    #[serde(default)]
    pub replacement_identity: Option<yinz_types::session_update::ServerIdentity>,
    /// Tell the servers recorded here from processes that got their pids later. Absent if they
    /// could not be read, and from the journals of v0.1.3 and earlier.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_incarnation: Option<ProcessIncarnation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replacement_incarnation: Option<ProcessIncarnation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovery_source_incarnation: Option<ProcessIncarnation>,
    /// A restarted old-generation server recovering a pre-commit source crash.
    #[serde(default)]
    pub recovery_source_identity: Option<yinz_types::session_update::ServerIdentity>,
    #[serde(default)]
    pub source_restored: bool,
    /// Durable forward-only decision written before readers/input are enabled.
    #[serde(default)]
    pub handoff_committed: bool,
    pub migration: Option<yinz_types::session_migration::SessionMigrationInventory>,
    pub release: Option<serde_json::Value>,
    pub participants: Vec<Participant>,
    /// Client and SSH host installations that this update ended without. An
    /// [`unpublished`](Participant::unpublished) one can still hold what was staged there, and
    /// nothing took effect. Any other is on another host than the server and has or may have the
    /// release: its rollback is due. The next update of the installation settles both.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub left_behind: Vec<Participant>,
    /// Client and SSH host installations that have the release of this committed update, and that
    /// could not be asked to accept it. Their next update commits them, or their user does.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub commit_pending: Vec<Participant>,
    #[serde(default)]
    pub remote_helpers: Vec<RemoteHelper>,
    pub snapshot: PathBuf,
    pub mapping: Option<yinz_types::session_migration::SessionMigrationMap>,
    /// Written before asking a client to exec. Disappearance after this point
    /// is ambiguous until that original client acknowledges replacement readiness.
    #[serde(default)]
    pub restart_attempted: Vec<yinz_types::data::ClientId>,
    pub restarted_clients: Vec<yinz_types::data::ClientId>,
    pub disconnected_clients: Vec<yinz_types::data::ClientId>,
    pub restart_required: Vec<yinz_types::data::ClientId>,
    pub errors: Vec<String>,
    /// Each native window's bound record (#257), keyed by its original client. A retry names
    /// it, so a newer attempt reuses it. Complete keeps a launched original's record while it
    /// is recoverable and discards the rest when unclaimed (#428).
    #[serde(default)]
    pub native_records: Vec<(yinz_types::data::ClientId, PathBuf)>,
}

impl Journal {
    /// The host whose installations this process can change itself.
    pub(super) fn server_host(&self) -> Option<&str> {
        self.participants
            .iter()
            .find(|participant| matches!(participant.route, Route::Server))
            .map(|participant| participant.installation.host.as_str())
    }

    /// What is due in `installation` since this update finished without it.
    pub(super) fn due(&self, installation: &Installation) -> Option<ParticipantRequest> {
        let has = |participants: &[Participant]| {
            participants
                .iter()
                .any(|participant| same_installation(&participant.installation, installation))
        };
        let operation = self.operation.clone();
        if !matches!(self.phase, Phase::Complete | Phase::Failed) {
            None
        } else if self.commits_pending() && has(&self.commit_pending) {
            Some(ParticipantRequest::Commit { operation })
        } else if has(&self.left_behind) {
            Some(ParticipantRequest::Rollback {
                operation,
                // Another operation can own the installation only once this one has ended there,
                // so another owner means nothing is left.
                prepare_unconfirmed: true,
            })
        } else {
            None
        }
    }

    /// Whether [`Self::commit_pending`] is decided. Until then the update can still change it.
    pub(super) fn commits_pending(&self) -> bool {
        self.phase == Phase::Complete && self.handoff_committed
    }

    pub fn native_record(&self, original: yinz_types::data::ClientId) -> Option<PathBuf> {
        self.native_records
            .iter()
            .find(|(id, _)| *id == original)
            .map(|(_, path)| path.clone())
    }

    pub fn record_native(&mut self, original: yinz_types::data::ClientId, record: PathBuf) {
        self.native_records.retain(|(id, _)| *id != original);
        self.native_records.push((original, record));
    }

    /// Take a client out of the update. Returns false, changing nothing, if its installation may
    /// have been published and no other participant can finish or roll back that installation.
    pub fn release_client(&mut self, client: yinz_types::data::ClientId) -> bool {
        if let Some(index) = self
            .participants
            .iter()
            .position(|participant| matches!(participant.route, Route::Client(id) if id == client))
        {
            let shared = self
                .participants
                .iter()
                .enumerate()
                .any(|(other, participant)| {
                    other != index
                        && same_installation(
                            &participant.installation,
                            &self.participants[index].installation,
                        )
                });
            if !shared && !self.participants[index].unpublished() {
                return false;
            }
            let participant = self.participants.remove(index);
            if !shared && participant.state != ParticipantState::Inventoried {
                self.left_behind.push(participant);
            }
        }
        if !self.disconnected_clients.contains(&client) {
            self.disconnected_clients.push(client);
        }
        true
    }

    /// The state that this update already reached in `installation`, for a client that joins it.
    /// A client that comes back continues where its last connection stopped.
    pub fn join_state(&mut self, installation: &Installation) -> ParticipantState {
        if let Some(sharing) = self
            .participants
            .iter()
            .find(|participant| same_installation(&participant.installation, installation))
        {
            return sharing.state;
        }
        match self
            .left_behind
            .iter()
            .position(|participant| same_installation(&participant.installation, installation))
        {
            Some(index) => self.left_behind.remove(index).state,
            None => ParticipantState::Inventoried,
        }
    }
}

/// Finished updates that something is due from in `installation`, with the paths of their journals.
pub(super) fn updates_due(
    updates: &Path,
    installation: &Installation,
) -> Result<Vec<(PathBuf, Journal, ParticipantRequest)>> {
    let mut found = Vec::new();
    for entry in fs::read_dir(updates).context("read recorded updates")? {
        let path = entry
            .context("read recorded update")?
            .path()
            .join("journal.json");
        // Journals of other sessions are only consulted. One that cannot be read is theirs to
        // report.
        let Some(journal) = fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Journal>(&bytes).ok())
        else {
            continue;
        };
        if let Some(request) = journal.due(installation) {
            found.push((path, journal, request));
        }
    }
    Ok(found)
}

// These prefixes identify the update failure in format-1 journals, including
// journals written before named recovery could report the outcome.
pub(super) const PREPARATION_FAILED: &str = "Preparation failed: ";
pub(super) const PUBLICATION_FAILED: &str = "Publication failed: ";
pub(super) const HANDOFF_FAILED: &str = "Handoff failed: ";
/// The session that a recovery restored ended before the update did. This is no reason for the
/// update to have failed, so [`Journal::failed_update_reason`] leaves it out.
pub(super) const RESTORED_SESSION_ENDED: &str = "Restored session ended: ";

impl Journal {
    pub(super) fn failed_update_reason(&self) -> Option<&str> {
        if !self.source_restored {
            // Discovery stopped without staging an installation.
            return self.errors.last().map(String::as_str);
        }
        // Rollback can also follow a coordinator interruption with no recorded
        // update failure. Its own retry diagnostics belong only to the history.
        self.errors.iter().map(String::as_str).find(|error| {
            [PREPARATION_FAILED, PUBLICATION_FAILED, HANDOFF_FAILED]
                .iter()
                .any(|prefix| error.starts_with(prefix))
        })
    }
}

impl Journal {
    pub(super) fn restored_session_ending(&self) -> Option<&str> {
        self.errors
            .iter()
            .rev()
            .find_map(|error| error.strip_prefix(RESTORED_SESSION_ENDED))
    }
}

pub struct Store {
    pub directory: PathBuf,
    pub journal: Journal,
    _lock: File,
}

impl Store {
    pub fn open(socket: &Path, data_dir: &Path, operation: &str) -> Result<Self> {
        // Recovery addresses a recorded operation, without requesting a mode.
        Self::open_inner(socket, data_dir, Some(operation), None)
    }

    #[cfg(test)]
    pub fn open_active(socket: &Path, data_dir: &Path) -> Result<Self> {
        Self::open_inner(socket, data_dir, None, None)
    }

    #[cfg(test)]
    pub fn open_with_source(
        socket: &Path,
        data_dir: &Path,
        operation: &str,
        source_build: bool,
    ) -> Result<Self> {
        Self::open_with_channel(
            socket,
            data_dir,
            operation,
            source_build,
            Default::default(),
        )
    }

    pub fn open_with_channel(
        socket: &Path,
        data_dir: &Path,
        operation: &str,
        source_build: bool,
        channel: yinz_types::session_update::ReleaseChannel,
    ) -> Result<Self> {
        Self::open_inner(
            socket,
            data_dir,
            Some(operation),
            Some((source_build, channel)),
        )
    }

    fn open_inner(
        socket: &Path,
        data_dir: &Path,
        operation: Option<&str>,
        requested: Option<(bool, yinz_types::session_update::ReleaseChannel)>,
    ) -> Result<Self> {
        use std::os::unix::fs::OpenOptionsExt;
        if let Some(operation) = operation {
            uuid::Uuid::parse_str(operation).context("invalid update operation id")?;
        }
        let root = data_dir.join("updates");
        yinz_runtime::shared::ensure_secure_dir(&root)
            .context("secure update journal directory")?;
        let socket = yinz_runtime::session_update::canonical_socket(socket)?;
        let active_path = yinz_runtime::session_update::record(data_dir, &socket)?;
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .mode(0o600)
            .open(active_path.with_extension("lock"))
            .context("open session update lock")?;
        lock.try_lock()
            .context("an update coordinator is already running for this session")?;
        let actual_operation = match fs::read(&active_path) {
            Ok(bytes) => {
                let active: String =
                    serde_json::from_slice(&bytes).context("read active update operation")?;
                uuid::Uuid::parse_str(&active).context("invalid active update operation")?;
                let old: Journal = serde_json::from_slice(
                    &fs::read(root.join(&active).join("journal.json"))
                        .context("read previous update journal")?,
                )
                .context("decode previous update journal")?;
                if matches!(old.phase, Phase::Complete | Phase::Failed) {
                    operation.unwrap_or(&active).to_owned()
                } else {
                    if let Some((source_build, channel)) = requested {
                        yinz_runtime::session_update::ensure_matching_mode(
                            old.source_build,
                            old.channel,
                            source_build,
                            channel,
                        )?;
                    }
                    active
                }
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => operation
                .context("this session has no recorded update to recover")?
                .to_owned(),
            Err(e) => return Err(e).context("inspect active update operation"),
        };
        let directory = root.join(&actual_operation);
        yinz_runtime::shared::ensure_secure_dir(&directory)
            .context("secure operation directory")?;
        let directory = directory
            .canonicalize()
            .context("resolve operation directory")?;
        let path = directory.join("journal.json");
        let (source_build, channel) = requested.unwrap_or_default();
        let journal = match fs::read(&path) {
            Ok(bytes) => {
                let mut journal: Journal =
                    serde_json::from_slice(&bytes).context("decode interrupted update journal")?;
                anyhow::ensure!(
                    journal.format == 1
                        && journal.operation == actual_operation
                        && journal.source_socket == socket,
                    "update journal identity or format mismatch"
                );
                if matches!(journal.phase, Phase::Complete | Phase::Failed)
                    && journal.finished_at.is_none()
                {
                    // An older version finished it. The save below changes the file time.
                    journal.finished_at = yinz_runtime::session_update::file_time(&path);
                }
                if !matches!(journal.phase, Phase::Complete | Phase::Failed) && requested.is_some()
                {
                    yinz_runtime::session_update::ensure_matching_mode(
                        journal.source_build,
                        journal.channel,
                        source_build,
                        channel,
                    )?;
                }
                // The snapshot always lives in this operation directory. A
                // relative path recorded from a relative data directory must
                // not depend on whichever directory this process started in.
                if journal.snapshot.is_relative() {
                    journal.snapshot = directory.join(
                        journal
                            .snapshot
                            .file_name()
                            .context("interrupted snapshot path has no file name")?,
                    );
                }
                journal
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && operation.is_some() => Journal {
                format: 1,
                channel,
                source_build,
                operation: actual_operation.clone(),
                phase: Phase::Discover,
                finished_at: None,
                source_socket: socket.clone(),
                replacement_socket: socket.with_file_name(
                    yinz_types::session_update::replacement_name(&actual_operation),
                ),
                source: None,
                replacement: None,
                replacement_identity: None,
                recovery_source_identity: None,
                source_incarnation: None,
                replacement_incarnation: None,
                recovery_source_incarnation: None,
                source_restored: false,
                handoff_committed: false,
                migration: None,
                release: None,
                participants: Vec::new(),
                left_behind: Vec::new(),
                commit_pending: Vec::new(),
                remote_helpers: Vec::new(),
                snapshot: directory.join("snapshot.json"),
                mapping: None,
                restart_attempted: Vec::new(),
                restarted_clients: Vec::new(),
                disconnected_clients: Vec::new(),
                restart_required: Vec::new(),
                errors: Vec::new(),
                native_records: Vec::new(),
            },
            Err(e) => return Err(e).context("read update journal"),
        };
        if requested.is_some() {
            discard_finished_terminal_contents(&root);
        }
        let store = Self {
            directory,
            journal,
            _lock: lock,
        };
        store.save()?;
        // Reopening a finished update must not hide the one that another session has since
        // started under this name.
        if !matches!(store.journal.phase, Phase::Complete | Phase::Failed) || !active_path.exists()
        {
            atomic_json(&active_path, &actual_operation)?;
        }
        Ok(store)
    }
    pub fn save(&self) -> Result<()> {
        atomic_json(&self.directory.join("journal.json"), &self.journal)
    }
    pub(super) fn begin_preparation(&mut self, release: &update::Release) -> Result<()> {
        self.journal.release =
            Some(serde_json::to_value(release).context("record pinned release")?);
        self.phase(Phase::Prepare)
            .with_context(|| format!("{PREPARATION_FAILED}could not record the Prepare phase"))
    }
    pub fn phase(&mut self, phase: Phase) -> Result<()> {
        self.journal.phase = phase;
        if !matches!(phase, Phase::Complete | Phase::Failed) {
            self.journal.finished_at = None;
        } else if self.journal.finished_at.is_none() {
            self.journal.finished_at =
                yinz_runtime::session_update::epoch_millis(std::time::SystemTime::now());
        }
        self.save()?;
        if matches!(phase, Phase::Complete | Phase::Failed) {
            // Only now that the outcome is durable: until then the snapshot is what the terminals
            // are recovered from.
            discard_terminal_contents(&self.directory);
        }
        if phase == Phase::Complete {
            self.discard_native_records();
        }
        log::info!(
            "session update operation={} phase={phase:?}",
            self.journal.operation
        );
        Ok(())
    }
}

impl Store {
    /// At Complete, keep each record of a launched original (one in `restart_attempted`) that
    /// is still recoverable on disk: its original, or a consumption marker plus the backup.
    /// `--resume-client` recovers such an original whether or not a holder claims the record
    /// right now (#428), so a successor that was refused, crashed mid-consume or relinquished
    /// leaves the same state before or after Complete. Every other record (never launched,
    /// nothing left to admit, or a partial retire) is removed when no launch claims it, which
    /// also finishes a partial retire. A busy, replaced or unverifiable entry is logged and
    /// kept, never forced.
    fn discard_native_records(&self) {
        let operation = uuid::Uuid::parse_str(&self.journal.operation).ok();
        for (original, path) in &self.journal.native_records {
            if let Some(operation) = operation
                && self.journal.restart_attempted.contains(original)
            {
                match yinz_client::update::resume::record_recoverable(path, operation, *original) {
                    Ok(false) => {},
                    Ok(true) => {
                        log::info!(
                            "keeping native resume record {} of original client {original} for \
                             `yinz update --resume-client` recovery",
                            path.display()
                        );
                        continue;
                    },
                    Err(error) => {
                        log::warn!(
                            "kept native resume record {} for original client {original}: {error:#}",
                            path.display()
                        );
                        continue;
                    },
                }
            }
            match yinz_client::update::resume::discard_unclaimed(path) {
                Ok(outcome) if outcome.complete() => {},
                Ok(outcome) => log::warn!(
                    "kept part of native resume record {} for original client {original}: {outcome:?}",
                    path.display()
                ),
                Err(error) => log::warn!(
                    "kept native resume record {} for original client {original}: {error:#}",
                    path.display()
                ),
            }
        }
    }
}

/// How the unpublished copy of a snapshot is named, by [`atomic_snapshot`] and by the servers
/// (`yinz_bus::migration::save_snapshot`).
const UNPUBLISHED_SNAPSHOT: &str = ".migration-";

/// The files in an operation's directory that hold what the session's terminals show. A process
/// that dies while it saves the snapshot leaves its unpublished copy.
fn terminal_contents(directory: &Path) -> Result<Vec<PathBuf>> {
    let mut contents = Vec::new();
    for entry in fs::read_dir(directory).context("read operation directory")? {
        let entry = entry.context("read operation directory")?;
        let name = entry.file_name();
        if name == "snapshot.json" || name.to_string_lossy().starts_with(UNPUBLISHED_SNAPSHOT) {
            contents.push(entry.path());
        }
    }
    Ok(contents)
}

/// The outcome of the update stands whether or not this works. The next update tries again.
fn discard_terminal_contents(directory: &Path) {
    let contents = terminal_contents(directory)
        .context("find the terminal contents of a finished update")
        .to_log()
        .unwrap_or_default();
    for path in contents {
        match fs::remove_file(&path) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {},
            removed => removed
                .with_context(|| {
                    format!(
                        "remove the terminal contents of a finished update at {}",
                        path.display()
                    )
                })
                .non_fatal(),
        }
    }
}

/// Whether the update in `directory` has an outcome, after which it never resumes, and whether it
/// built from source. `None` if its journal cannot be read.
fn recorded_outcome(directory: &Path) -> Option<(bool, bool)> {
    #[derive(Deserialize)]
    struct Recorded {
        phase: Phase,
        #[serde(default)]
        source_build: bool,
    }
    let bytes = fs::read(directory.join("journal.json")).ok()?;
    let recorded: Recorded = serde_json::from_slice(&bytes).ok()?;
    Some((
        matches!(recorded.phase, Phase::Complete | Phase::Failed),
        recorded.source_build,
    ))
}

/// Whether the update in `directory` built from source and never resumes.
pub(super) fn ended_source_build(directory: &Path) -> bool {
    recorded_outcome(directory) == Some((true, true))
}

/// Earlier versions kept the terminal contents of finished updates, and a process can die before
/// it removes them.
fn discard_finished_terminal_contents(updates: &Path) {
    let Ok(entries) = fs::read_dir(updates) else {
        return;
    };
    for directory in entries.flatten().map(|entry| entry.path()) {
        if terminal_contents(&directory).is_ok_and(|contents| !contents.is_empty())
            && recorded_outcome(&directory).is_some_and(|(ended, _)| ended)
        {
            discard_terminal_contents(&directory);
        }
    }
}

pub fn atomic_json(path: &Path, value: &impl Serialize) -> Result<()> {
    publish_json(path, ".tmp", value)
}

/// [`atomic_json`] for the snapshot. A copy that is never published can be told from a journal's
/// and is removed with the snapshot.
pub(super) fn atomic_snapshot(path: &Path, value: &impl Serialize) -> Result<()> {
    publish_json(path, UNPUBLISHED_SNAPSHOT, value)
}

fn publish_json(path: &Path, staging_prefix: &str, value: &impl Serialize) -> Result<()> {
    let parent = path.parent().context("journal has no parent")?;
    let mut file = tempfile::Builder::new()
        .prefix(staging_prefix)
        .tempfile_in(parent)
        .context("stage update journal")?;
    serde_json::to_writer(&mut file, value).context("write update journal")?;
    file.flush().context("flush update journal")?;
    file.as_file().sync_all().context("sync update journal")?;
    file.persist(path).context("publish update journal")?;
    File::open(parent)
        .context("open update journal directory")?
        .sync_all()
        .context("sync update journal directory")
}
