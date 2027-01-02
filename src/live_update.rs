//! Host-local update participation. Helpers outlive the client and server that started them.
use crate::update;
use isahc::{config::RedirectPolicy, prelude::*, HttpClient};
use std::{
    fs::{File, OpenOptions},
    io::{Read, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    time::Duration,
};
use yinz_runtime::errors::prelude::*;
use yinz_types::{
    session_update::{Capabilities, Installation},
    update_client::{ParticipantInvocation, ParticipantRequest},
};
mod artifacts;
mod coordinator;
mod journal;
mod source_build;
mod transport;
pub(crate) use coordinator::{run_with_channel as coordinator_main, settle};

pub(crate) fn recover_operation(
    paths: &yinz_runtime::RuntimePaths,
    data_dir: &Path,
    operation: &str,
) -> Result<()> {
    uuid::Uuid::parse_str(operation).context("invalid interrupted update identity")?;
    let path = data_dir
        .join("updates")
        .join(operation)
        .join("journal.json");
    let journal: journal::Journal =
        serde_json::from_slice(&std::fs::read(&path).context("read interrupted session update")?)
            .context("decode interrupted session update")?;
    anyhow::ensure!(
        journal.format == 1 && journal.operation == operation,
        "interrupted update identity or format mismatch"
    );
    // Runtime directories can disappear across reboots while the durable
    // journal and installation claim survive. Restore the private directory
    // before Store canonicalizes the socket and derives its session lock.
    yinz_runtime::shared::ensure_secure_dir(
        journal
            .source_socket
            .parent()
            .context("recorded session socket has no parent")?,
    )
    .context("restore interrupted update socket directory")?;
    coordinator::run(paths, &journal.source_socket, data_dir, operation)
}

pub(crate) fn recover_session(
    paths: &yinz_runtime::RuntimePaths,
    session: &str,
    data_dir: Option<&Path>,
) -> Result<()> {
    yinz_session::sessions::validate_session_name(session).map_err(anyhow::Error::msg)?;
    // A reboot can remove the socket directory while the session journal survives.
    yinz_runtime::shared::ensure_secure_dir(paths.socket_dir())
        .context("restore session update socket directory")?;
    let data_dir = data_dir.unwrap_or(paths.data_dir());
    let recovered = recover_latest(paths, session, data_dir);
    // A later update of the session does not settle what an earlier one is owed.
    match installations_due(data_dir, &paths.socket_dir().join(session)) {
        Ok(lines) => {
            for line in lines {
                println!("{line}");
            }
        },
        Err(error) => log::error!("list installations of other hosts: {error:#}"),
    }
    recovered
}

/// What the user can do on other hosts for the finished updates of the session at `socket`.
fn installations_due(data_dir: &Path, socket: &Path) -> Result<Vec<String>> {
    let mut lines = Vec::new();
    for journal in yinz_runtime::session_update::finished_updates(data_dir, socket)? {
        // One that this release cannot read is skipped, as it is when the updates are searched.
        let Ok(journal) = serde_json::from_value::<journal::Journal>(journal) else {
            continue;
        };
        let accept = journal
            .commit_pending
            .iter()
            .filter(|_| journal.commits_pending())
            .map(|participant| (participant, "--committed", "still has to accept"));
        let undo = journal
            .left_behind
            .iter()
            .filter(|participant| !participant.unpublished())
            .map(|participant| (participant, "--rolled-back", "still has to undo"));
        for (participant, option, due) in accept.chain(undo) {
            let installation = &participant.installation;
            let place = match &participant.route {
                journal::Route::Remote { host, .. } => format!("SSH host {host}"),
                journal::Route::Client(_) | journal::Route::Server => format!(
                    "the client host that has {} in {}",
                    installation.host,
                    installation.data_dir.join(".update-host-id").display()
                ),
            };
            let line = format!(
                "The installation {} {due} update {}. Run this on {place}: {} --data-dir {} \
                 update --recover {option} {}",
                installation.executable.display(),
                journal.operation,
                crate::agent_hooks::shell_quote(&installation.executable),
                crate::agent_hooks::shell_quote(&installation.data_dir),
                journal.operation,
            );
            let line = printable(&line);
            if !lines.contains(&line) {
                lines.push(line);
            }
        }
    }
    if !lines.is_empty() {
        lines.push(
            "Where that command has already run, nothing more is needed. This host learns of it \
             only from the next update of that installation."
                .into(),
        );
    }
    Ok(lines)
}

fn recover_latest(
    paths: &yinz_runtime::RuntimePaths,
    session: &str,
    data_dir: &Path,
) -> Result<()> {
    let (socket, recorded) =
        yinz_runtime::session_update::latest_update(data_dir, &paths.socket_dir().join(session))?
            .context("this session has no recorded update to recover")?;
    let recorded = recorded["operation"]
        .as_str()
        .context("update journal has no operation")?;
    let mut store = journal::Store::open(&socket, data_dir, recorded)?;
    anyhow::ensure!(
        store.journal.operation == recorded,
        "another session has started update {} under this session's earlier name; finish that \
         update first, then try again",
        store.journal.operation
    );
    let operation = &store.journal.operation;
    let journal = match store.journal.phase {
        journal::Phase::Complete | journal::Phase::Failed => {
            // The outcome stands, whatever becomes of a temporary directory.
            coordinator::cleanup_remote_helpers(paths, &mut store).non_fatal();
            store.journal
        },
        journal::Phase::Discover if store.journal.source.is_none() => {
            // Discovery saves the source inventory before starting any update work.
            // A different server may already own the original socket name.
            let reason = format!(
                "Update {operation} ended before recording the identity of session {session}."
            );
            store.journal.errors.push(reason.clone());
            store.phase(journal::Phase::Failed)?;
            bail!("{reason} Start a new update in the intended session.");
        },
        _ => {
            anyhow::ensure!(
                store.journal.source.is_some(),
                "update {operation} has no recorded source identity for session {session}"
            );
            eprintln!(
                "Recovering session {}, update {operation} (recorded phase {:?}).",
                session.escape_debug(),
                store.journal.phase
            );
            if store.journal.source_build && store.journal.phase == journal::Phase::Discover {
                eprintln!(
                    "Follow compilation in the Yinz source update pane or its log at {}.",
                    store
                        .directory
                        .join("source/build.log")
                        .to_string_lossy()
                        .escape_debug()
                );
            }
            coordinator::run_store(paths, store)?
        },
    };
    let outcome = match journal.phase {
        journal::Phase::Complete if journal.handoff_committed => {
            "The updated installation was kept."
        },
        journal::Phase::Complete => "The installation was already up to date.",
        journal::Phase::Failed if journal.source_restored => {
            "The previous installation was restored."
        },
        journal::Phase::Failed => "The update did not take effect.",
        phase => bail!(
            "Update {} for session {session} still requires recovery (phase {phase:?}).",
            journal.operation
        ),
    };
    for line in outcome_lines(session, &journal, outcome) {
        println!("{line}");
    }
    Ok(())
}

fn outcome_lines(session: &str, journal: &journal::Journal, outcome: &str) -> Vec<String> {
    let mut lines = vec![format!(
        "Session {}, update {}: {outcome}",
        session.escape_debug(),
        journal.operation
    )];
    if journal.phase == journal::Phase::Failed {
        if let Some(reason) = journal.failed_update_reason() {
            lines.push(format!("Update failed: {}", printable(reason)));
        }
        if let Some(ending) = journal.restored_session_ending() {
            lines.push(format!("Note: {}", printable(ending)));
        }
        lines.push("Start a new update in the intended session to try again.".into());
    }
    for helper in journal
        .remote_helpers
        .iter()
        .filter(|helper| !helper.cleaned)
    {
        lines.push(printable(&format!(
            "The temporary directory {} is still on SSH host {}. Run this command again once that \
             host answers, or remove the directory there.",
            helper.directory.display(),
            helper.host
        )));
    }
    lines
}

/// Keeps control characters off the terminal, and commands in a message as they have to be typed.
fn printable(message: &str) -> String {
    message
        .chars()
        .map(|c| {
            if c.is_control() {
                c.escape_debug().to_string()
            } else {
                c.into()
            }
        })
        .collect()
}

pub(crate) const SESSION_RECOVERY_HINT: &str =
    "To recover a pending session update, run `yinz update --recover --session SESSION` on the server host. Use the original session name. If you customized --data-dir or YINZ_SOCKET_DIR, use the original values.";

pub(crate) fn resume_client_update(
    paths: &yinz_runtime::RuntimePaths,
    session: &str,
    data_dir: Option<&Path>,
    original: u32,
    current: u32,
) -> Result<()> {
    yinz_client::remote_sessions::validate_name(session)?;
    let data_dir = data_dir
        .map(Path::to_path_buf)
        .unwrap_or_else(|| paths.data_dir().to_path_buf());
    coordinator::resume_client(
        paths,
        &paths.socket_dir().join(session),
        &data_dir,
        yinz_types::data::ClientId::new(original),
        yinz_types::data::ClientId::new(current),
    )?;
    println!("Client replacement confirmed; session update recovery completed.");
    Ok(())
}

pub(crate) fn capabilities() -> Capabilities {
    Capabilities {
        pane_metadata: true,
        app_panes: true,
        prerelease_update: true,
        source_binary_sha256: yinz_runtime::session_update::running_executable_digest().ok(),
        source_update: true,
        native_source_update: true,
        native_remote_resume: true,
        renamed_native_restart: true,
        build_version: yinz_runtime::consts::VERSION.into(),
        client_server: yinz_runtime::consts::CLIENT_SERVER_CONTRACT_VERSION,
        ssh_bootstrap: yinz_runtime::consts::REMOTE_BOOTSTRAP_VERSION,
        update: yinz_types::session_update::PROTOCOL_VERSION,
        migration: yinz_types::session_migration::SESSION_MIGRATION_FORMAT,
    }
}

fn http_client() -> Result<HttpClient> {
    HttpClient::builder()
        .connect_timeout(Duration::from_secs(20))
        .timeout(Duration::from_secs(600))
        .redirect_policy(RedirectPolicy::Limit(10))
        .build()
        .context("initialize participant release downloader")
}

/// The source session's effective configuration. Layouts its actions name resolve against the
/// discovered layout dir, as they did when the source loaded it.
fn decode_configuration(
    search: &yinz_runtime::ConfigSearch,
    value: &serde_json::Value,
) -> Result<yinz_config::config::Config> {
    let layout_dir = yinz_config::config::session_layout_dir(None, search);
    yinz_config::config::Config::from_kdl_in(
        value
            .as_str()
            .context("update configuration is not KDL text")?,
        None,
        layout_dir.as_deref(),
    )
    .map_err(|error| anyhow!("{error}"))
    .context("decode effective update configuration")
}

fn executable_version(executable: &Path) -> Result<String> {
    let output = yinz_process::ssh::bootstrap_output(
        std::process::Command::new(executable).arg("--version"),
        Duration::from_secs(20),
        None,
    )
    .context("read installed executable version")?;
    anyhow::ensure!(
        output.status.success(),
        "installed executable version query failed"
    );
    let stdout = std::str::from_utf8(&output.stdout).context("decode executable version")?;
    let version = stdout
        .trim()
        .strip_prefix("yinz ")
        .context("invalid executable version response")?;
    update::version(version)?;
    Ok(version.to_owned())
}

fn validate_capabilities(executable: &Path) -> Result<Capabilities> {
    let output = yinz_process::ssh::bootstrap_output(
        std::process::Command::new(executable).arg(yinz_types::session_update::CAPABILITIES_ARG),
        Duration::from_secs(20),
        None,
    )
    .context("query staged update capabilities")?;
    anyhow::ensure!(
        output.status.success(),
        "staged executable does not support session updates"
    );
    let peer: Capabilities =
        serde_json::from_slice(&output.stdout).context("decode staged update capabilities")?;
    let ours = capabilities();
    anyhow::ensure!(
        peer.client_server == ours.client_server
            && peer.ssh_bootstrap == ours.ssh_bootstrap
            && peer.update == ours.update
            && peer.migration == ours.migration,
        "staged executable has incompatible update or migration contracts"
    );
    Ok(peer)
}

fn inventory(executable: &Path, data_dir: &Path) -> Result<Installation> {
    // Update participants sharing this data directory retain the same identity.
    // Do not use a process-global override: SSH aliases must resolve identically.
    std::fs::create_dir_all(data_dir).context("prepare participant data directory")?;
    let data_dir = data_dir
        .canonicalize()
        .context("resolve participant data directory")?;
    let identity_path = data_dir.join(".update-host-id");
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(data_dir.join(".update-host-id.lock"))
        .context("open participant identity lock")?;
    lock.lock().context("lock participant identity")?;
    let host = match std::fs::read_to_string(&identity_path) {
        Ok(id) => {
            anyhow::ensure!(
                uuid::Uuid::parse_str(id.trim()).is_ok(),
                "invalid participant host identity"
            );
            id.trim().to_owned()
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let id = uuid::Uuid::new_v4().to_string();
            let mut temp =
                tempfile::NamedTempFile::new_in(&data_dir).context("stage participant identity")?;
            temp.write_all(id.as_bytes())
                .context("write participant identity")?;
            temp.as_file()
                .sync_all()
                .context("sync participant identity")?;
            temp.persist(&identity_path)
                .context("publish participant identity")?;
            std::fs::File::open(&data_dir)
                .context("open participant identity directory")?
                .sync_all()
                .context("persist participant identity directory")?;
            id
        },
        Err(e) => return Err(e).context("read participant host identity"),
    };
    Ok(Installation {
        host,
        executable: executable
            .canonicalize()
            .context("resolve participant executable")?,
        data_dir,
        running_version: yinz_runtime::consts::VERSION.into(),
        installed_version: executable_version(executable)?,
        target: update::target(std::env::consts::OS, std::env::consts::ARCH)?.into(),
        capabilities: capabilities(),
    })
}

// Raw release objects are the original on-disk format. Older helpers also
// refuse to prepare when this value differs from the release they were given.
const ROLLED_BACK_RECEIPT: &str = "rolled_back";
/// Another update released what this operation had staged. Unlike [`ROLLED_BACK_RECEIPT`], it
/// also answers for a rollback that arrives once the other update owns the installation.
const DISCARDED_RECEIPT: &str = "discarded";

struct ParticipantReceipt {
    path: PathBuf,
}

impl ParticipantReceipt {
    fn new(executable: &Path, data_dir: &Path, operation: &str) -> Result<Self> {
        use sha2::{Digest, Sha256};
        uuid::Uuid::parse_str(operation).context("invalid update operation id")?;
        let executable = executable
            .canonicalize()
            .context("resolve participant installation")?;
        let key = update::hex(&Sha256::digest(executable.as_os_str().as_encoded_bytes()));
        let path = data_dir
            .join("updates")
            .join(operation)
            .join("participants")
            .join(format!("{key}.json"));
        Ok(Self { path })
    }

    fn lock(&self, operation: &str) -> Result<File> {
        let directory = self
            .path
            .parent()
            .context("participant receipt has no parent")?;
        yinz_runtime::shared::ensure_secure_dir(directory)
            .context("secure participant receipts")?;
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(nix::libc::O_NOFOLLOW)
            .open(self.path.with_extension("lock"))
            .context("open participant receipt lock")?;
        match lock.try_lock() {
            Ok(()) => {},
            Err(std::fs::TryLockError::WouldBlock) => bail!(
                "Participant for operation {operation} is busy. Wait for preparation to finish. \
                 {SESSION_RECOVERY_HINT}"
            ),
            Err(std::fs::TryLockError::Error(error)) => {
                return Err(error).context("lock participant receipt");
            },
        }
        Ok(lock)
    }

    fn pinned_release(&self) -> Result<Option<serde_json::Value>> {
        let pinned: Option<serde_json::Value> = update::transaction::read_json(&self.path)?;
        let decision = pinned.as_ref().and_then(serde_json::Value::as_str);
        anyhow::ensure!(
            decision != Some(ROLLED_BACK_RECEIPT),
            "this operation was rolled back; begin a new update"
        );
        anyhow::ensure!(
            decision != Some(DISCARDED_RECEIPT),
            "another update took over this installation; begin a new update"
        );
        Ok(pinned)
    }

    /// A receipt that cannot be read proves nothing, and a rollback replaces it.
    fn discarded(&self) -> bool {
        update::transaction::read_json::<serde_json::Value>(&self.path)
            .is_ok_and(|receipt| receipt.is_some_and(|receipt| receipt == DISCARDED_RECEIPT))
    }

    /// The caller holds the installation locks and the lock of this receipt.
    fn roll_back(
        &self,
        mut transaction: Option<update::transaction::Transaction>,
        prepare_unconfirmed: bool,
        discarded: bool,
    ) -> Result<()> {
        if let Some(transaction) = &mut transaction {
            transaction.rollback_participant(prepare_unconfirmed)?;
        }
        if discarded {
            return Ok(());
        }
        self.record(ROLLED_BACK_RECEIPT)
    }

    fn record(&self, decision: &str) -> Result<()> {
        journal::atomic_json(&self.path, &decision)?;
        // atomic_json synced the participants directory. Its own entry and
        // ancestors can still be new, even if a previous attempt made them.
        let directory = self
            .path
            .parent()
            .context("participant receipt has no parent")?
            .canonicalize()
            .context("resolve participant receipt directory")?;
        sync_receipt_parents(&directory, |_, parent| parent.sync_all())
    }
}

fn sync_receipt_parents(
    directory: &Path,
    mut sync: impl FnMut(&Path, &File) -> std::io::Result<()>,
) -> Result<()> {
    use nix::unistd::{access, AccessFlags};
    for parent in directory.ancestors().skip(1) {
        // No entry could have been created by this participant beyond the
        // first pre-existing, non-writable ancestor (e.g. /home).
        match access(parent, AccessFlags::W_OK) {
            Ok(()) => {},
            Err(nix::errno::Errno::EACCES | nix::errno::Errno::EROFS) => break,
            Err(error) => return Err(error).context("check participant directory access"),
        }
        let file = match File::open(parent) {
            #[cfg(target_os = "macos")]
            Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
                OpenOptions::new()
                    .read(true)
                    .custom_flags(nix::libc::O_SEARCH)
                    .open(parent)
            },
            #[cfg(target_os = "linux")]
            Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
                // Linux O_PATH descriptors cannot be fsynced. Flushing the
                // receipt's filesystem covers every entry up to its mount root.
                let receipt_dir = File::open(directory).context("open participant receipts")?;
                return nix::unistd::syncfs(receipt_dir).context("sync participant filesystem");
            },
            result => result,
        }
        .with_context(|| format!("open participant directory {}", parent.display()))?;
        sync(parent, &file)
            .with_context(|| format!("sync participant directory {}", parent.display()))?;
    }
    Ok(())
}

/// Release what `operation` staged here if its session journal is on another host, or finished
/// without this installation. The caller holds the installation locks and has established that
/// the operation published nothing. Returns false if the operation is unfinished on this host,
/// whose coordinator then decides.
pub(crate) fn discard_foreign_staging(
    executable: &Path,
    data_dir: &Path,
    operation: &str,
    discard: impl FnOnce() -> Result<()>,
) -> Result<bool> {
    let receipt = ParticipantReceipt::new(executable, data_dir, operation)?;
    if update::transaction::unfinished_on_this_host(data_dir, operation)? {
        return Ok(false);
    }
    // A helper that still works for the operation holds this lock.
    let _guard = receipt.lock(operation)?;
    // The operation can still be running, and must neither publish nor require recovery. Record
    // that first: if this helper dies in between, the staged files are found and discarded again.
    receipt.record(DISCARDED_RECEIPT)?;
    discard().context("discard an update that never took effect here")?;
    Ok(true)
}

/// What the user decided for a session update whose coordinator cannot reach this installation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Decision {
    Commit,
    RollBack,
}

/// Carry out what the server host said is due here for `operation`, and nothing else.
pub(crate) fn settle_installation(
    executable: &Path,
    data_dir: &Path,
    operation: &str,
    decision: Decision,
) -> Result<()> {
    anyhow::ensure!(
        uuid::Uuid::parse_str(operation).is_ok(),
        "{operation} is not a session update. Copy the command that `yinz update --recover \
         --session SESSION` prints on the server host"
    );
    anyhow::ensure!(
        !update::transaction::unfinished_on_this_host(data_dir, operation)?,
        "the session of update {operation} is on this host, and the update has not finished. Run \
         `yinz update --recover --session SESSION` here"
    );
    let mut transaction =
        update::transaction::Transaction::recorded(executable, data_dir, operation)?;
    let receipt = ParticipantReceipt::new(executable, data_dir, operation)?;
    let _guard = receipt.lock(operation)?;
    match decision {
        Decision::Commit => transaction
            .commit()
            .context("only an installation that has the release can accept it"),
        Decision::RollBack => {
            let discarded = receipt.discarded();
            receipt.roll_back(Some(transaction), discarded, discarded)
        },
    }
}

pub(crate) fn participate(
    paths: &yinz_runtime::RuntimePaths,
    invocation: ParticipantInvocation,
) -> Result<serde_json::Value> {
    let data_dir = invocation
        .data_dir
        .unwrap_or_else(|| paths.data_dir().to_path_buf());
    let executable = invocation.executable;
    match invocation.request {
        ParticipantRequest::Inventory => serde_json::to_value(inventory(&executable, &data_dir)?)
            .context("encode installation inventory"),
        ParticipantRequest::SourceChunk {
            operation,
            artifact,
            offset,
            bytes,
        } => artifacts::receive(&data_dir, &operation, &artifact, offset, &bytes),
        ParticipantRequest::Prepare { operation, release } => {
            let receipt = ParticipantReceipt::new(&executable, &data_dir, &operation)?;
            update::transaction::recover_previous(
                paths,
                &executable,
                &data_dir,
                &operation,
                || receipt.pinned_release().map(|_| ()),
            )?;
            transport::preflight_local_sessions(paths)?;
            let _guard = receipt.lock(&operation)?;
            match receipt.pinned_release()? {
                Some(pinned) => {
                    anyhow::ensure!(
                        pinned == release,
                        "operation id reused with different release metadata"
                    );
                    if let Some(transaction) = update::transaction::Transaction::lookup(
                        &executable,
                        &data_dir,
                        &operation,
                    )? {
                        anyhow::ensure!(
                            transaction.status() != update::transaction::Status::RolledBack,
                            "this operation was rolled back; begin a new update"
                        );
                        // Transaction::prepare refuses an interrupted Staging journal,
                        // so fail before downloading the release again.
                        anyhow::ensure!(
                            transaction.status() != update::transaction::Status::Staging,
                            "update preparation was interrupted; recover operation {operation} before retrying"
                        );
                        return serde_json::to_value(transaction.status())
                            .context("encode existing participant status");
                    }
                },
                None => {
                    anyhow::ensure!(release.is_object(), "invalid participant release metadata");
                    journal::atomic_json(&receipt.path, &release)?;
                },
            }
            let release: update::Release =
                serde_json::from_value(release).context("decode pinned release")?;
            let identity = inventory(&executable, &data_dir)?;
            let target = update::version(&release.tag_name)?;
            anyhow::ensure!(
                release.source.is_some()
                    || (update::version(&identity.installed_version)? <= target
                        && update::version(&identity.running_version)? <= target),
                "refusing to downgrade a newer update participant"
            );
            let prepared = if release.source.is_some() {
                artifacts::prepare(&release, &identity.target, &data_dir, &operation)?
            } else {
                let client = http_client()?;
                update::prepare(
                    &release,
                    &identity.target,
                    &mut |url, output| update::download(&client, url, output),
                    &mut |_| {},
                )?
            };
            let staged = validate_capabilities(&prepared.source.join("yinz"))?;
            if let Some(source) = &release.source {
                let artifact = source
                    .artifacts
                    .iter()
                    .find(|artifact| artifact.target == identity.target)
                    .context("source artifact missing for staged participant")?;
                anyhow::ensure!(staged.source_update && staged.source_binary_sha256.as_deref() == Some(&artifact.binary_sha256),
                    "staged executable lacks source update support or reports the wrong source identity");
            }
            let mut transaction = update::transaction::Transaction::prepare(
                &prepared.source,
                &executable,
                &data_dir,
                &operation,
            )?;
            // Downloads happen without installation locks. A different operation
            // may have finished meanwhile; check again while both locks are held.
            if release.source.is_none()
                && update::version(&executable_version(&executable)?)? > target
            {
                transaction.rollback().context("discard staged downgrade")?;
                bail!("installation became newer during preparation; refusing downgrade");
            }
            serde_json::to_value(transaction.status())
                .context("encode prepared installation status")
        },
        ParticipantRequest::Rollback {
            operation,
            prepare_unconfirmed,
        } => {
            let receipt = ParticipantReceipt::new(&executable, &data_dir, &operation)?;
            let _guard = receipt.lock(&operation)?;
            let discarded = receipt.discarded();
            update::transaction::Transaction::lookup_for_rollback(
                &executable,
                &data_dir,
                &operation,
                prepare_unconfirmed || discarded,
                |transaction| {
                    receipt.roll_back(transaction, prepare_unconfirmed || discarded, discarded)
                },
            )
            .context("roll back participant installation")?;
            serde_json::to_value(update::transaction::Status::RolledBack)
                .context("encode rollback status")
        },
        request => {
            let operation = request
                .operation()
                .context("participant operation is missing")?;
            if matches!(request, ParticipantRequest::Publish { .. }) {
                ParticipantReceipt::new(&executable, &data_dir, operation)?.pinned_release()?;
            }
            let mut transaction =
                update::transaction::Transaction::open(&executable, &data_dir, operation)?;
            match request {
                ParticipantRequest::Publish { .. } => transaction.publish()?,
                ParticipantRequest::Commit { .. } => transaction.commit()?,
                ParticipantRequest::Status { .. } => {},
                ParticipantRequest::Inventory
                | ParticipantRequest::SourceChunk { .. }
                | ParticipantRequest::Rollback { .. }
                | ParticipantRequest::Prepare { .. } => {
                    unreachable!()
                },
            }
            serde_json::to_value(transaction.status()).context("encode installation status")
        },
    }
}

pub(crate) fn participant_main(paths: &yinz_runtime::RuntimePaths) -> Result<()> {
    const REQUEST_LIMIT: u64 = 2 * 1024 * 1024;
    let mut input = Vec::new();
    std::io::stdin()
        .take(REQUEST_LIMIT + 1)
        .read_to_end(&mut input)
        .context("read update participant request")?;
    anyhow::ensure!(
        input.len() as u64 <= REQUEST_LIMIT,
        "update participant request is too large"
    );
    let invocation = serde_json::from_slice(&input).context("decode update participant request")?;
    let result = participate(paths, invocation).map_err(|error| format!("{error:#}"));
    serde_json::to_writer(std::io::stdout().lock(), &result)
        .context("write update participant reply")?;
    Ok(())
}

#[cfg(test)]
#[path = "unit/live_update.rs"]
mod tests;
