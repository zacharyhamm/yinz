mod ending;
#[cfg(test)]
pub(super) use ending::every_program_has_ended;

use super::*;
use super::{
    journal::{same_installation, Journal, Participant, ParticipantState, Phase, Route, Store},
    transport::Connection,
};
use std::{process::Command as Process, time::Instant};
use yinz_types::{
    data::{ClientId, SessionConnection},
    session_update::{replacement_name, Command, Inventory, ReleaseChannel},
    update_client::{ClientReply, ClientRequest, Request},
};

#[cfg(test)]
std::thread_local! {
    /// Subprocess regressions exercise failed readiness without waiting a minute.
    pub(super) static CLIENT_READY_TIMEOUT: std::cell::Cell<Duration> = const { std::cell::Cell::new(Duration::from_secs(60)) };
    pub(super) static PREPARATION_TIMEOUT: std::cell::Cell<Duration> = const { std::cell::Cell::new(Duration::from_secs(60)) };
    /// Replaces how long a client may take to answer, for a test with a stopped client.
    pub(super) static CLIENT_ANSWER_TIMEOUT: std::cell::Cell<Option<Duration>> = const { std::cell::Cell::new(None) };
    /// The version this worktree's staged build reports for the pinned release, when the
    /// release's label differs from it: a stable-labelled fixture update of a prerelease build
    /// (#258). Only comparisons with a participant's or replacement's actual running or
    /// installed version use it; label decisions keep the tag.
    pub(super) static PINNED_BUILD_VERSION: std::cell::RefCell<Option<semver::Version>> = const { std::cell::RefCell::new(None) };
}

/// The version an executable built for `release` reports. That is the release label, except
/// for a test fixture that pins this worktree's build under another label (#258).
fn pinned_build_version(release: &update::Release) -> Result<semver::Version> {
    #[cfg(test)]
    if let Some(version) = PINNED_BUILD_VERSION.with_borrow(Clone::clone) {
        return Ok(version);
    }
    update::version(&release.tag_name)
}

/// An explicit user selection binds a current attachment to one missing original.
/// The binding is proved by a real exec and restored-frame receipt, never by a
/// matching version or installation alone.
pub(super) fn resume_client(
    paths: &yinz_runtime::RuntimePaths,
    socket: &Path,
    data_dir: &Path,
    original: ClientId,
    current: ClientId,
) -> Result<()> {
    let (socket, active) = yinz_runtime::session_update::latest_update(data_dir, socket)?
        .context("this session has no recorded update to recover")?;
    let operation = active["operation"]
        .as_str()
        .context("update journal has no operation")?;
    let mut store = Store::open(&socket, data_dir, operation)?;
    anyhow::ensure!(
        store.journal.operation == operation,
        "the active update changed; inspect its status before retrying"
    );
    anyhow::ensure!(
        store.journal.handoff_committed,
        "this update has not committed a replacement session"
    );
    anyhow::ensure!(
        store.journal.restart_attempted.contains(&original),
        "original client {original} has no recorded replacement attempt"
    );
    // A native original whose successor reached readiness but never retired its record stays
    // recoverable after Complete: the record on disk, not a live claim, decides (#428).
    let native_pending = native_recoverable(&store.journal, original);
    let completed = store.journal.phase == Phase::Complete;
    if completed && store.journal.restarted_clients.contains(&original) && !native_pending {
        return Ok(());
    }
    anyhow::ensure!(
        matches!(
            store.journal.phase,
            Phase::Reconnect | Phase::Commit | Phase::RecoveryRequired
        ) || (completed && native_pending),
        "this update is not awaiting client recovery"
    );
    let mut replacement =
        locate_server(&store, true)?.context("the recorded replacement server is unavailable")?;
    let inventory: Inventory =
        serde_json::from_value(replacement.request(operation, Command::Inventory)?)
            .context("inspect replacement clients")?;
    let original_inventory = store
        .journal
        .source
        .as_ref()
        .context("missing original session")?;
    anyhow::ensure!(
        inventory.session == original_inventory.session
            && inventory.assets.update_target.as_deref() == Some(operation),
        "replacement no longer owns this update's session"
    );
    let resumed_for_original = |client: &yinz_types::session_update::Client| {
        client
            .resumed
            .as_ref()
            .is_some_and(|(op, id)| op == operation && *id == original)
    };
    // A still-attached successor whose record stayed recoverable is stale: a newer attempt
    // supersedes it, and only a resumed client outside this snapshot proves the recovery.
    let stale: Vec<ClientId> = inventory
        .clients
        .iter()
        .filter(|client| resumed_for_original(client))
        .map(|client| client.id)
        .collect();
    let already_ready = !native_pending && !stale.is_empty();
    let result = (|| -> Result<()> {
        if !already_ready {
            let attached = inventory
                .clients
                .iter()
                .find(|client| client.id == current)
                .context("selected replacement client is no longer attached; list clients again")?;
            anyhow::ensure!(attached.supports_update, "selected client does not support in-place replacement; update it manually on its host first");
            anyhow::ensure!(
                attached.resumed.is_none(),
                "selected client already acknowledged another original attachment"
            );
            let expected = store
                .journal
                .participants
                .iter()
                .find(
                    |participant| matches!(participant.route, Route::Client(id) if id == original),
                )
                .context("original client has no prepared installation")?
                .installation
                .clone();
            let actual: Installation = serde_json::from_value(client_participant(
                &mut replacement,
                operation,
                current,
                ParticipantRequest::Inventory,
            )?)
            .context("identify selected recovery client installation")?;
            anyhow::ensure!(same_installation(&expected, &actual), "selected client belongs to a different host or installation; choose the original client's replacement attachment");
            let release: update::Release = serde_json::from_value(
                store
                    .journal
                    .release
                    .clone()
                    .context("missing pinned update release")?,
            )
            .context("decode pinned recovery release")?;
            anyhow::ensure!(update::version(&actual.installed_version)? == pinned_build_version(&release)?, "selected client's installed executable is not the pinned release; repair that installation before retrying");
            anyhow::ensure!(release.source.is_some() || update::version(&actual.running_version)? <= pinned_build_version(&release)?, "selected client is running a newer release; refusing to downgrade it during recovery");
            anyhow::ensure!(
                release.source.is_none() || attached.supports_source_update,
                "selected recovery client does not support source updates"
            );
            let migration = store
                .journal
                .migration
                .as_ref()
                .context("missing original client focus")?;
            let mapping = store
                .journal
                .mapping
                .as_ref()
                .context("missing restored pane mapping")?;
            let focus = migration
                .clients
                .iter()
                .find(|focus| focus.client_id == original);
            let target = SessionConnection {
                name: Some(inventory.session.clone().into()),
                tab_position: focus
                    .and_then(|focus| focus.tab_id)
                    .and_then(|id| migration.tabs.iter().position(|tab| tab.tab_id == id))
                    .map(|index| yinz_types::internal_ids::TabNumber::new(index as u32 + 1)),
                pane_id: focus.and_then(|focus| focus.pane_id).and_then(|id| {
                    mapping
                        .panes
                        .iter()
                        .find(|(old, _)| *old == id)
                        .map(|(_, new)| *new)
                }),
                ..Default::default()
            };
            client_participant(
                &mut replacement,
                operation,
                current,
                ParticipantRequest::Publish {
                    operation: operation.into(),
                },
            )?;
            if !store.journal.restart_required.contains(&original) {
                store.journal.restart_required.push(original);
            }
            store.save()?;
            if attached.native_update {
                // The current window prepares (reusing the journal's record), then launches
                // with a fresh grant for the original from this replacement.
                restart_native(
                    &mut store,
                    &mut replacement,
                    None,
                    current,
                    original,
                    expected.executable,
                    target,
                )?;
            } else {
                let acknowledgement: ClientReply = serde_json::from_value(replacement.request(
                    operation,
                    Command::Client {
                        client: current,
                        request: Request {
                            token: uuid::Uuid::new_v4().to_string(),
                            request: ClientRequest::Restart {
                                native: None,
                                operation: operation.into(),
                                source_client: original,
                                executable: expected.executable,
                                target,
                            },
                        },
                    },
                )?)
                .context("decode explicit client replacement acknowledgement")?;
                anyhow::ensure!(
                    matches!(acknowledgement, ClientReply::Restarting),
                    "selected client did not acknowledge restart"
                );
            }
            let deadline = Instant::now() + Duration::from_secs(60);
            loop {
                let inventory: Inventory =
                    serde_json::from_value(replacement.request(operation, Command::Inventory)?)
                        .context("wait for explicitly recovered client readiness")?;
                if inventory
                    .clients
                    .iter()
                    .any(|client| resumed_for_original(client) && !stale.contains(&client.id))
                {
                    break;
                }
                anyhow::ensure!(
                    Instant::now() < deadline,
                    "selected client did not acknowledge restored readiness; backups retained"
                );
                std::thread::park_timeout(Duration::from_millis(25));
            }
        }
        if !store.journal.restarted_clients.contains(&original) {
            store.journal.restarted_clients.push(original);
        }
        store.journal.restart_required.retain(|id| *id != original);
        store
            .journal
            .disconnected_clients
            .retain(|id| *id != original);
        store.save()?;
        if completed {
            // Commit and source retirement already ran before Complete.
            return Ok(());
        }
        let mut source = locate_server(&store, false)?;
        finish_forward(paths, &mut store, source.as_mut(), Some(&mut replacement))
    })();
    if let Err(error) = &result {
        store
            .journal
            .errors
            .push(format!("Explicit client recovery failed: {error:#}"));
        if store.journal.phase == Phase::Complete {
            store.save()?;
        } else {
            store.phase(Phase::RecoveryRequired)?;
        }
    }
    result
}

/// Whether `original`'s bound record still holds input a newer attempt can admit. A record
/// that cannot be verified is reported and treated as not pending, as before #428.
fn native_recoverable(journal: &Journal, original: ClientId) -> bool {
    let Some(path) = journal.native_record(original) else {
        return false;
    };
    let recoverable = uuid::Uuid::parse_str(&journal.operation)
        .context("invalid update operation id")
        .and_then(|operation| {
            yinz_client::update::resume::record_recoverable(&path, operation, original)
        });
    match recoverable {
        Ok(recoverable) => recoverable,
        Err(error) => {
            log::warn!(
                "native resume record {} of original client {original} cannot be recovered: \
                 {error:#}",
                path.display()
            );
            false
        },
    }
}

pub fn run(
    paths: &yinz_runtime::RuntimePaths,
    socket: &Path,
    data_dir: &Path,
    operation: &str,
) -> Result<()> {
    let store = Store::open(socket, data_dir, operation)?;
    anyhow::ensure!(
        store.journal.operation == operation,
        "another update now owns this session"
    );
    run_store(paths, store).map(|_| ())
}

pub fn run_with_channel(
    paths: &yinz_runtime::RuntimePaths,
    socket: &Path,
    data_dir: &Path,
    operation: &str,
    source_build: bool,
    channel: ReleaseChannel,
) -> Result<()> {
    let store = Store::open_with_channel(socket, data_dir, operation, source_build, channel)?;
    let current = store.directory.clone();
    std::thread::scope(|scope| {
        // Large builds take a while to remove, and this update need not wait for that.
        scope.spawn(|| source_build::discard_earlier(&data_dir.join("updates"), &current));
        run_store(paths, store).map(|_| ())
    })
}

/// End an update that its session did not outlive, before a new one of any kind is asked for.
/// Only changes one that is still in Discover.
pub fn settle(socket: &Path, data_dir: &Path, operation: &str) -> Result<()> {
    let mut store = Store::open(socket, data_dir, operation)?;
    anyhow::ensure!(
        store.journal.operation == operation,
        "another update now owns this session"
    );
    if store.journal.phase != Phase::Discover
        || (store.journal.source.is_some() && !source_exited(&store))
    {
        return Ok(());
    }
    if let Err(error) = settle_discovery(&mut store) {
        // The status of the session's update shows the last one.
        let reason = format!("{error:#}");
        if store.journal.errors.last() != Some(&reason) {
            store.journal.errors.push(reason);
            store.save()?;
        }
        return Err(error);
    }
    let directory = store.directory.clone();
    // The next update waits for this lock.
    drop(store);
    discard_source_build(&directory);
    Ok(())
}

/// End an update in Discover. Its caller has established that the recorded source is dead, or
/// that none was recorded. Nothing was staged, so the only thing that can be left is the build
/// of a source update: `Err`, and nothing changed, while that may still run.
fn settle_discovery(store: &mut Store) -> Result<()> {
    const ENDED: &str = "The session ended before the update staged anything; no installation was \
                         changed";
    let build = store.directory.join("source");
    // Held until the outcome is recorded.
    let mut _stopped = None;
    if store.journal.source_build && store.journal.source.is_some() {
        record_source_build_failure(store, &anyhow!(ENDED))?;
        if store.journal.phase == Phase::Discover {
            let proof = source_build::prove_stopped(&build, &store.journal.operation)?;
            proof.abandon()?;
            _stopped = Some(proof);
        }
    }
    store.journal.errors.push(ENDED.into());
    store.phase(Phase::Failed)
}

/// The outcome of the update stands whether or not this works. The next update tries again.
fn discard_source_build(directory: &Path) {
    source_build::discard_ended(directory, Duration::from_secs(5))
        .context("remove the source build of a finished update")
        .non_fatal();
}

pub(super) fn run_store(paths: &yinz_runtime::RuntimePaths, store: Store) -> Result<Journal> {
    let directory = store.directory.clone();
    let result = drive_store(paths, store);
    // The store's lock is free again, so the next update does not wait for this.
    discard_source_build(&directory);
    result
}

fn drive_store(paths: &yinz_runtime::RuntimePaths, mut store: Store) -> Result<Journal> {
    if matches!(store.journal.phase, Phase::Complete | Phase::Failed) {
        return Ok(store.journal);
    }
    let mut source = None;
    let result = (|| {
        // A published session name now reaches the replacement. Reconnect by the
        // journal's process incarnation, never by an assumed socket/name association.
        source = if store.journal.source.is_some() {
            locate_server(&store, false)?
        } else {
            Some(Connection::connect(&store.journal.source_socket)?)
        };
        if source.is_none() && store.journal.phase == Phase::Discover {
            anyhow::ensure!(
                source_exited(&store),
                "the source server is unavailable; no installation was changed"
            );
            return settle_discovery(&mut store);
        }
        if source.is_none() && nothing_released(&store) && source_exited(&store) {
            return abandon_exited_source(paths, &mut store);
        }
        // Neither the session nor a server that a recovery started in its place.
        if store.journal.phase != Phase::Discover
            && !store.journal.handoff_committed
            && (source.is_none() || store.journal.recovery_source_identity.is_some())
            && ending::end_if_nothing_is_left(paths, &mut store)?
        {
            source = None;
            return Ok(());
        }
        let mut recreated = false;
        if !store.journal.handoff_committed && source.is_none() && store.journal.source.is_some() {
            match recreate_source(paths, &mut store) {
                Ok(recovery) => {
                    // recreate_source has already initialized and restored clients.
                    recreated = true;
                    source = Some(recovery);
                },
                Err(error) => {
                    store
                        .journal
                        .errors
                        .push(format!("Cold recovery incomplete: {error:#}"));
                    store.phase(Phase::RecoveryRequired)?;
                    return Err(error);
                },
            }
        }
        if !recreated
            && store.journal.recovery_source_identity.is_some()
            && let Some(source) = source.as_mut()
        {
            initialize_recovery_source(&store, source)?;
        }
        if store.journal.handoff_committed {
            finish_forward(paths, &mut store, source.as_mut(), None)
        } else if let Some(source) = source.as_mut() {
            if store.journal.phase == Phase::Discover {
                execute(paths, &mut store, source)
            } else {
                recover(paths, &mut store, source, None)
            }
        } else {
            store.phase(Phase::RecoveryRequired)?;
            Err(anyhow!("the recorded source server is unavailable; terminal ownership must be recovered before installation rollback"))
        }
    })();
    // Its rename fails for as long as another session has the name, and until then the advice has
    // to keep the user from ending the programs that the recovery protects.
    let result = result.map_err(|error: anyhow::Error| {
        let journal = &store.journal;
        if journal.handoff_committed
            || journal.source_restored
            || !journal.snapshot.exists()
            || ending::name_owner(&store) != ending::NameOwner::Taken
        {
            return error;
        }
        let session = journal
            .source
            .as_ref()
            .map_or_else(String::new, |source| source.session.clone());
        anyhow!("{error:#}. {}", ending::name_taken_note(&session))
    });
    if let Err(error) = &result {
        store.journal.errors.push(format!("{error:#}"));
        store.save()?;
        record_discovery_failure(&mut store, error)?;
        if let Some(source) = source.as_mut() {
            let told = source.request(
                &store.journal.operation,
                Command::Notify {
                    text: stopped_notice(error, &store.directory),
                },
            );
            if told.is_err() && nothing_released(&store) {
                // The session may have been quit meanwhile, and nobody else may come to release
                // the installations. A server closes its connections before it is gone.
                let deadline = Instant::now() + Duration::from_secs(10);
                while !source_exited(&store) && Instant::now() < deadline {
                    std::thread::park_timeout(Duration::from_millis(50));
                }
                if source_exited(&store) {
                    abandon_exited_source(paths, &mut store).non_fatal();
                }
            }
        }
    }
    result.map(|()| store.journal)
}

/// Introduces the names of the plugins that a preparation waits for.
const NAMED_LOADS: &str = " of ";

/// What the preparation of a session waits for. The names of loading plugins come last: a toast
/// drops what does not fit, and they take the most room.
fn describe_pending(
    work: &[yinz_types::session_migration::PreparationWork],
    plugins: &[String],
) -> String {
    use yinz_types::session_migration::PreparationWork;
    let mut pending: Vec<_> = work
        .iter()
        .filter(|work| **work != PreparationWork::PluginLoad)
        .map(|work| work.description().to_owned())
        .collect();
    if work.contains(&PreparationWork::PluginLoad) {
        let loading = PreparationWork::PluginLoad.description();
        pending.push(if plugins.is_empty() {
            loading.to_owned()
        } else {
            format!("{loading}{NAMED_LOADS}{}", plugins.join(", "))
        });
    }
    pending.join(", ")
}

fn waiting_notice(pending: &str) -> String {
    format!("Preparing session update: waiting for {pending}…")
}

/// The toast for a failed update. The directory follows the error, unless the error names loading
/// plugins: those can fill the toast, which would drop the directory.
fn stopped_notice(error: &anyhow::Error, directory: &Path) -> String {
    use yinz_types::session_migration::{PreparationWork, PLUGINS_STILL_LOADING};
    let error = format!("{error:#}");
    let directory = directory.display();
    let named_loads = format!("{}{NAMED_LOADS}", PreparationWork::PluginLoad.description());
    if error.contains(&named_loads) || error.contains(PLUGINS_STILL_LOADING) {
        format!("Yinz update stopped. Recovery details: {directory}. Reason: {error}")
    } else {
        format!("Yinz update stopped: {error}. Recovery details: {directory}")
    }
}

fn record_discovery_failure(store: &mut Store, error: &anyhow::Error) -> Result<()> {
    if store.journal.phase != Phase::Discover {
        return Ok(());
    }
    if store.journal.source_build {
        // A launched source worker may still own a build. Keep that operation
        // resumable until its result or cleanup is known, avoiding a second build.
        record_source_build_failure(store, error)
    } else {
        // Even transient discovery failures are terminal: nothing was prepared,
        // so a fresh request can safely rediscover on the user's chosen channel.
        store.phase(Phase::Failed)
    }
}

fn execute(
    paths: &yinz_runtime::RuntimePaths,
    store: &mut Store,
    source: &mut Connection,
) -> Result<()> {
    let operation = store.journal.operation.clone();
    let inventory: Inventory =
        serde_json::from_value(source.request(&operation, Command::Inventory)?)
            .context("decode source session inventory")?;
    record_source(store, &inventory)?;
    source.request(
        &operation,
        Command::Notify {
            text: if store.journal.source_build {
                "Preparing a pinned build of local main…".into()
            } else {
                format!(
                    "Checking the latest Yinz release ({})…",
                    store.journal.channel.label()
                )
            },
        },
    )?;
    if store.journal.source_build {
        let release = build_source_release(paths, store, source, &inventory)?;
        let inventory: Inventory =
            serde_json::from_value(source.request(&operation, Command::Inventory)?)
                .context("refresh participants after source compilation")?;
        return execute_release(paths, store, source, inventory, release);
    }
    let http = http_client()?;
    let release = resolve_release(store, &mut |url, out| update::download(&http, url, out))?;
    execute_release(paths, store, source, inventory, release)
}

/// A crash after pinning but before preparation must not rediscover a newer tag.
fn resolve_release(
    store: &mut Store,
    download: &mut impl FnMut(&str, &mut dyn std::io::Write) -> Result<()>,
) -> Result<update::Release> {
    if let Some(pinned) = &store.journal.release {
        return serde_json::from_value(pinned.clone()).context("decode pinned update release");
    }
    let release = update::discover(store.journal.channel, download)?;
    store.journal.release = Some(serde_json::to_value(&release).context("pin selected release")?);
    store.save()?;
    Ok(release)
}

fn record_source_build_failure(store: &mut Store, error: &anyhow::Error) -> Result<()> {
    let build = store.directory.join("source");
    let finished = std::fs::read(build.join("result.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
        .is_some_and(|result| result["success"].is_boolean());
    if error.is::<source_build::TerminalFailure>()
        || finished
        || !build.join("launch.json").exists()
    {
        store.phase(Phase::Failed)?;
    }
    Ok(())
}

fn source_client_targets(
    store: &mut Store,
    source: &mut Connection,
    inventory: &Inventory,
    targets: &mut std::collections::BTreeSet<String>,
) -> Result<()> {
    for client in &inventory.clients {
        anyhow::ensure!(
            client.supports_update && client.supports_source_update,
            "client {} must be upgraded before a source update",
            client.id
        );
        let Some(installation) = client_installation(store, source, inventory, client.id)
            .context("inventory source-update client")?
        else {
            continue;
        };
        anyhow::ensure!(
            installation.capabilities.source_update,
            "client {} does not support source artifacts; upgrade it first",
            client.id
        );
        targets.insert(installation.target);
    }
    Ok(())
}

fn build_source_release(
    paths: &yinz_runtime::RuntimePaths,
    store: &mut Store,
    source: &mut Connection,
    inventory: &Inventory,
) -> Result<update::Release> {
    use yinz_types::update_client::SourceArtifact;
    let operation = store.journal.operation.clone();
    let mut targets = std::collections::BTreeSet::new();
    let server = self::inventory(
        &inventory.executable,
        inventory
            .assets
            .data_dir
            .as_deref()
            .unwrap_or(paths.data_dir()),
    )?;
    targets.insert(server.target);
    source_client_targets(store, source, inventory, &mut targets)?;
    let migration: yinz_types::session_migration::SessionMigrationInventory =
        serde_json::from_value(source.request(&operation, Command::PrepareMigration)?)
            .context("preflight source update terminals")?;
    let config = decode_configuration(paths.config(), &inventory.configuration)?;
    for host in &migration.remote_hosts {
        targets.insert(transport::remote_target(host, &config.env)?);
    }
    anyhow::ensure!(
        targets.iter().all(|target| matches!(
            target.as_str(),
            "x86_64-unknown-linux-gnu" | "aarch64-unknown-linux-gnu"
        )),
        "source updates require Linux x86_64 or aarch64 on every participant"
    );
    let build = source_build::build(store, inventory, &targets.into_iter().collect::<Vec<_>>())?;
    let data_dir = store
        .directory
        .parent()
        .and_then(Path::parent)
        .context("update data directory")?;
    let mut artifacts = Vec::new();
    for (target, path) in &build.artifacts {
        let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(
            std::fs::File::open(path).context("open source package")?,
        ));
        let mut binary_hash = None;
        for entry in archive.entries().context("read source package")? {
            let mut entry = entry.context("read source package entry")?;
            if entry.path().context("read source package path")? == Path::new("yinz") {
                use sha2::{Digest, Sha256};
                let mut hash = Sha256::new();
                let mut bytes = [0; 65536];
                loop {
                    let count = entry.read(&mut bytes).context("hash source executable")?;
                    if count == 0 {
                        break;
                    }
                    hash.update(&bytes[..count]);
                }
                anyhow::ensure!(binary_hash.is_none(), "duplicate source executable");
                binary_hash = Some(update::hex(&hash.finalize()));
            }
        }
        let archive_hash = artifacts::digest_file(path)?;
        anyhow::ensure!(
            build.sha256.get(target) == Some(&archive_hash),
            "pinned source archive changed after build completion"
        );
        let artifact = SourceArtifact {
            target: target.clone(),
            sha256: archive_hash,
            size: std::fs::metadata(path)
                .context("measure source archive")?
                .len(),
            binary_sha256: binary_hash.context("source archive has no executable")?,
        };
        let mut input = std::fs::File::open(path).context("open pinned source archive")?;
        artifacts::stage_local(data_dir, &operation, &artifact, &mut input)?;
        artifacts.push(artifact);
    }
    Ok(update::Release {
        channel: Default::default(),
        tag_name: build.version,
        assets: Vec::new(),
        source: Some(update::SourceRelease {
            commit: build.commit,
            artifacts,
        }),
    })
}

fn transfer_source_artifact(
    paths: &yinz_runtime::RuntimePaths,
    store: &Store,
    source: &mut Connection,
    index: usize,
    artifact: &yinz_types::update_client::SourceArtifact,
) -> Result<()> {
    let path = store
        .directory
        .join("source-artifacts")
        .join(format!("{}.tar.gz", artifact.target));
    anyhow::ensure!(
        artifacts::digest_file(&path)? == artifact.sha256,
        "pinned source artifact changed"
    );
    let mut file = std::fs::File::open(path).context("open source artifact for transfer")?;
    let mut offset = 0;
    let mut buffer = [0; 65536];
    loop {
        let count = file
            .read(&mut buffer)
            .context("read source artifact chunk")?;
        if count == 0 {
            break;
        }
        let reply = participant(
            paths,
            source,
            &store.journal,
            index,
            ParticipantRequest::SourceChunk {
                operation: store.journal.operation.clone(),
                artifact: artifact.clone(),
                offset,
                bytes: buffer[..count].to_vec(),
            },
        )?;
        let acknowledged = reply["offset"]
            .as_u64()
            .context("missing source transfer offset")?;
        anyhow::ensure!(
            acknowledged >= offset + count as u64 && acknowledged <= artifact.size,
            "source artifact acknowledgement offset mismatch"
        );
        std::io::Seek::seek(&mut file, std::io::SeekFrom::Start(acknowledged))
            .context("resume source transfer")?;
        offset = acknowledged;
    }
    anyhow::ensure!(offset == artifact.size, "source artifact length changed");
    Ok(())
}

fn require_prerelease_support(
    release: &update::Release,
    installation: &Installation,
) -> Result<()> {
    anyhow::ensure!(
        release.source.is_some()
            || update::version(&release.tag_name)?.pre.is_empty()
            || installation.capabilities.prerelease_update,
        "participant {} does not support prerelease updates; update it manually first",
        installation.executable.display()
    );
    Ok(())
}

/// Check every terminal without pausing the session or changing anything in it. The answer can
/// be out of date by the time of the transfer, which prepares the session again.
fn check_transfer(
    store: &Store,
    source: &mut Connection,
) -> Result<yinz_types::session_migration::SessionMigrationInventory> {
    serde_json::from_value(source.request(&store.journal.operation, Command::PrepareMigration)?)
        .context("decode session transfer check")
}

/// Find the hosts that take part and report a session that cannot be transferred, before
/// anything is staged. The session must be open again when this returns: staging downloads and
/// uploads releases, which can take minutes, and a paused session discards what is typed.
fn preflight_update(
    store: &Store,
    source: &mut Connection,
) -> Result<yinz_types::session_migration::SessionMigrationInventory> {
    match check_transfer(store, source) {
        Ok(migration) => return Ok(migration),
        Err(error) => log::info!(
            "session update operation={} settles the session before staging: {error:#}",
            store.journal.operation
        ),
    }
    // The check also refuses what preparation resolves: watchers, open overlays and work in
    // flight. Pause for that alone. A refusal that remains is a reason to stop now.
    let migration = wait_for_update_preparation(store, source)?;
    source
        .request(&store.journal.operation, Command::AbortMigration)
        .context("reopen the session while its update is staged")?;
    Ok(migration)
}

fn wait_for_update_preparation(
    store: &Store,
    source: &mut Connection,
) -> Result<yinz_types::session_migration::SessionMigrationInventory> {
    #[cfg(test)]
    let timeout = PREPARATION_TIMEOUT.get();
    #[cfg(not(test))]
    let timeout = Duration::from_secs(60);
    wait_for_update_preparation_until(store, source, Instant::now() + timeout)
}

fn wait_for_update_preparation_until(
    store: &Store,
    source: &mut Connection,
    deadline: Instant,
) -> Result<yinz_types::session_migration::SessionMigrationInventory> {
    use yinz_types::session_migration::MigrationPreparation;
    let operation = &store.journal.operation;
    let mut reported = None;
    let mut last_report = Instant::now();
    let mut pending = "preparation progress from the session".to_owned();
    let result = (|| loop {
        anyhow::ensure!(Instant::now() < deadline, "preparation deadline reached");
        let reply = source.reply_until(operation, Command::PrepareUpdate, deadline)?;
        let progress: MigrationPreparation =
            serde_json::from_value(reply.result.map_err(anyhow::Error::msg)?)
                .context("decode update preparation progress")?;
        match progress {
            MigrationPreparation::Ready(inventory) => return Ok(inventory),
            MigrationPreparation::Waiting(work) => {
                pending = describe_pending(&work, &reply.loading_plugins);
                if reported.as_ref() != Some(&pending)
                    || last_report.elapsed() >= Duration::from_secs(5)
                {
                    source.request_until(
                        operation,
                        Command::Notify {
                            text: waiting_notice(&pending),
                        },
                        deadline,
                    )?;
                    reported = Some(pending.clone());
                    last_report = Instant::now();
                }
                // Polling releases both server threads to consume completion
                // events, bounded by this preparation attempt's deadline.
                std::thread::park_timeout(
                    Duration::from_millis(100)
                        .min(deadline.saturating_duration_since(Instant::now())),
                );
            },
        }
    })();
    if Instant::now() >= deadline {
        result.with_context(|| {
            format!("session update preparation timed out while waiting for {pending}")
        })
    } else {
        result
    }
}

// Only an inventory read may be skipped after confirming the owner left the same server.
fn client_installation(
    store: &mut Store,
    source: &mut Connection,
    inventory: &Inventory,
    client: ClientId,
) -> Result<Option<Installation>> {
    let operation = &store.journal.operation;
    // Ask whether it answers first: this can run with the session paused.
    let error = if detach_silent_client(store, source, client)? {
        anyhow!("client {client} did not detach after failing to answer")
    } else {
        match client_participant(source, operation, client, ParticipantRequest::Inventory) {
            Ok(value) => {
                return serde_json::from_value(value)
                    .context("decode client installation")
                    .map(Some)
            },
            Err(error) => {
                // A client may fall silent between the probe and its inventory reply.
                if error
                    .to_string()
                    .contains(yinz_types::update_client::CLIENT_TIMED_OUT)
                {
                    detach_silent_client(store, source, client)?;
                }
                error
            },
        }
    };
    let current: Inventory = serde_json::from_value(
        source
            .request(operation, Command::Inventory)
            .context("recheck update participants")?,
    )
    .context("decode update participants")?;
    anyhow::ensure!(
        server_identity(&current) == server_identity(inventory),
        "server changed while checking disconnected client {client}"
    );
    if current.clients.iter().any(|c| c.id == client) {
        return Err(error);
    }
    if !store.journal.disconnected_clients.contains(&client) {
        store.journal.disconnected_clients.push(client);
        store.save()?;
    }
    Ok(None)
}

fn inventory_update_clients(
    store: &mut Store,
    source: &mut Connection,
    inventory: &Inventory,
    release: &update::Release,
) -> Result<()> {
    let operation = store.journal.operation.clone();
    for client in &inventory.clients {
        if store
            .journal
            .participants
            .iter()
            .any(|participant| matches!(participant.route, Route::Client(id) if id == client.id))
        {
            continue;
        }
        if !client.supports_update || (release.source.is_some() && !client.supports_source_update) {
            let disconnected = source.request(
                &operation,
                Command::DisconnectUpdateClient { client: client.id },
            );
            // One that has just left on its own is as good as disconnected.
            if let Err(error) = disconnected
                && !client_left(source, &operation, client.id)?
            {
                return Err(error);
            }
            if !store.journal.disconnected_clients.contains(&client.id) {
                store.journal.disconnected_clients.push(client.id);
            }
            store.save()?;
            continue;
        }
        let Some(installation) = client_installation(store, source, inventory, client.id)? else {
            continue;
        };
        require_prerelease_support(release, &installation)?;
        let state = store.journal.join_state(&installation);
        store.journal.participants.push(Participant {
            installation,
            route: Route::Client(client.id),
            state,
        });
        store.save()?;
    }
    Ok(())
}

fn inventory_update_hosts(
    store: &mut Store,
    release: &update::Release,
    hosts: Vec<String>,
    config: &yinz_config::config::Config,
) -> Result<()> {
    let operation = store.journal.operation.clone();
    for host in hosts {
        let already_staged = store.journal.participants.iter().any(|participant| {
            matches!(&participant.route, Route::Remote { host: staged, .. } if staged == &host)
        });
        if already_staged {
            continue;
        }
        let (executable, directory, helper) = transport::bootstrap_remote(
            &host,
            release,
            &config.env,
            &operation,
            Some(&store.directory.clone()),
            |directory| {
                store.journal.remote_helpers.push(journal::RemoteHelper {
                    host: host.clone(),
                    directory: directory.to_owned(),
                    cleaned: false,
                });
                store.save()
            },
        )?;
        let value = transport::remote_participant(
            &host,
            &helper,
            &ParticipantInvocation {
                executable,
                data_dir: None,
                request: ParticipantRequest::Inventory,
            },
            &config.env,
        )?;
        let installation = serde_json::from_value(value).context("decode remote installation")?;
        store.journal.participants.push(Participant {
            installation,
            route: Route::Remote {
                host,
                helper,
                directory,
            },
            state: ParticipantState::Inventoried,
        });
        store.save()?;
    }
    Ok(())
}

/// Whether `client` is no longer attached. A server can report a failed request just before it
/// removes the client, so allow for that.
fn client_left(source: &mut Connection, operation: &str, client: ClientId) -> Result<bool> {
    let deadline = Instant::now() + Duration::from_secs(1);
    loop {
        let current: Inventory =
            serde_json::from_value(source.request(operation, Command::Inventory)?)
                .context("check whether an update client is still attached")?;
        if !current.clients.iter().any(|current| current.id == client) {
            return Ok(true);
        }
        if Instant::now() >= deadline {
            return Ok(false);
        }
        std::thread::park_timeout(Duration::from_millis(50));
    }
}

/// Whether `client` still reads and answers requests. The server lists a client until its
/// connection closes, which a sleeping machine or a dead link can put off for a long time.
fn client_answers(store: &Store, source: &mut Connection, client: ClientId) -> Result<bool> {
    let operation = &store.journal.operation;
    let current: Inventory = serde_json::from_value(source.request(operation, Command::Inventory)?)
        .context("find the session of an update client")?;
    // The server holds a connection for up to 30 seconds while it waits for a client, so ask on
    // one that can be given up earlier.
    let socket = store.journal.source_socket.with_file_name(&current.session);
    let probe = Connection::connect(&socket).and_then(|mut probe| {
        verify_identity(&mut probe, operation, &server_identity(&current))?;
        Ok(probe)
    });
    let mut probe = match probe {
        Ok(probe) => probe,
        Err(error) => {
            // That says nothing about the client. The next request to it decides.
            log::warn!("could not check whether client {client} answers: {error:#}");
            return Ok(true);
        },
    };
    let deadline = Instant::now() + client_answer_timeout(store.journal.phase);
    let reply = probe.request_until(
        operation,
        Command::Client {
            client,
            // Every client refuses to poll a token that it never saw, at once and without starting
            // any work. That it answers is all that matters.
            request: Request {
                token: uuid::Uuid::new_v4().to_string(),
                request: ClientRequest::Poll {
                    token: uuid::Uuid::new_v4().to_string(),
                },
            },
        },
        deadline,
    );
    Ok(match reply {
        Ok(_) => true,
        Err(error) => {
            Instant::now() < deadline
                && !format!("{error:#}").contains(yinz_types::update_client::CLIENT_TIMED_OUT)
        },
    })
}

/// How long a client may take to answer. A short network outage must not cost it the update, but
/// once the session may be paused, everyone attached waits for that answer. Both limits are
/// shorter than the 30 seconds after which the server answers in the client's place.
fn client_answer_timeout(phase: Phase) -> Duration {
    #[cfg(test)]
    if let Some(timeout) = CLIENT_ANSWER_TIMEOUT.get() {
        return timeout;
    }
    if matches!(phase, Phase::Discover | Phase::Prepare) {
        Duration::from_secs(20)
    } else {
        Duration::from_secs(10)
    }
}

/// Detach `client` if it no longer answers, and return whether that was so. The update then goes
/// on without it, as if it had left. It must not be asked to publish: nobody could tell whether
/// it did.
fn detach_silent_client(store: &Store, source: &mut Connection, client: ClientId) -> Result<bool> {
    if client_answers(store, source, client)? {
        return Ok(false);
    }
    log::warn!("client {client} does not answer; the update continues without it");
    let operation = &store.journal.operation;
    source
        .request(operation, Command::DisconnectUpdateClient { client })
        .context("detach a client that does not answer")
        .non_fatal();
    client_left(source, operation, client)?;
    Ok(true)
}

/// Whether a request to `client` failed because it left or stopped answering.
fn client_lost(store: &Store, source: &mut Connection, client: ClientId) -> Result<bool> {
    Ok(detach_silent_client(store, source, client)?
        || client_left(source, &store.journal.operation, client)?)
}

/// Continue without the clients that have left. Only one whose installation may have been
/// published stays.
fn release_departed_clients(
    store: &mut Store,
    attached: &[yinz_types::session_update::Client],
) -> Result<()> {
    let departed: Vec<_> = store
        .journal
        .participants
        .iter()
        .filter_map(|participant| match participant.route {
            Route::Client(id) if !attached.iter().any(|client| client.id == id) => Some(id),
            _ => None,
        })
        .collect();
    if departed.is_empty() {
        return Ok(());
    }
    for client in departed {
        store.journal.release_client(client);
    }
    store.save()
}

/// Stage every installation that is not staged yet, and return whether there was any.
fn prepare_update_participants(
    paths: &yinz_runtime::RuntimePaths,
    store: &mut Store,
    source: &mut Connection,
    release: &update::Release,
) -> Result<bool> {
    let mut staged = false;
    while let Some(index) = unique_participants(&store.journal)
        .into_iter()
        .find(|index| store.journal.participants[*index].state != ParticipantState::Prepared)
    {
        match stage_participant(paths, store, source, release, index) {
            Ok(()) => {
                set_installation_state(&mut store.journal, index, ParticipantState::Prepared);
                staged = true;
            },
            Err(error) => {
                // The session stays open meanwhile, so a client can detach or fall silent. The
                // others do not depend on it. Another client of the same installation takes its place.
                let Route::Client(client) = store.journal.participants[index].route else {
                    return Err(error);
                };
                if !client_lost(store, source, client).unwrap_or(false)
                    || !store.journal.release_client(client)
                {
                    return Err(error);
                }
                log::info!("client {client} was lost while its installation was staged: {error:#}");
            },
        }
        store.save()?;
    }
    Ok(staged)
}

fn stage_participant(
    paths: &yinz_runtime::RuntimePaths,
    store: &mut Store,
    source: &mut Connection,
    release: &update::Release,
    index: usize,
) -> Result<()> {
    let operation = store.journal.operation.clone();
    let Participant {
        installation,
        route,
        state,
    } = store.journal.participants[index].clone();
    require_prerelease_support(release, &installation)?;
    if state == ParticipantState::Inventoried && !matches!(route, Route::Server) {
        settle_earlier_updates(paths, store, source, index)
            .context("settle what earlier updates left in an installation")
            .non_fatal();
    }
    if let Some(source_release) = &release.source {
        anyhow::ensure!(
            installation.capabilities.source_update,
            "participant does not support source artifacts; update it first"
        );
        let artifact = source_release
            .artifacts
            .iter()
            .find(|artifact| artifact.target == installation.target)
            .context("a participant requires an unbuilt source target; retry a new update")?;
        transfer_source_artifact(paths, store, source, index, artifact)?;
    }
    set_installation_state(&mut store.journal, index, ParticipantState::Preparing);
    store.save()?;
    let request = ParticipantRequest::Prepare {
        operation,
        release: store
            .journal
            .release
            .clone()
            .context("missing pinned release")?,
    };
    let deadline = Instant::now() + Duration::from_secs(15 * 60);
    loop {
        match participant(paths, source, &store.journal, index, request.clone()) {
            // The client came back while the helper of its last connection still stages this.
            Err(error)
                if state == ParticipantState::Preparing
                    && format!("{error:#}").contains("is busy")
                    && Instant::now() < deadline =>
            {
                std::thread::park_timeout(Duration::from_secs(1));
            },
            result => {
                result?;
                break;
            },
        }
    }
    if !matches!(route, Route::Server) {
        // It refuses while another operation owns the installation, so none of them does.
        forget_earlier_updates(store, &installation)
            .context("settle what earlier updates left in an installation")
            .non_fatal();
    }
    Ok(())
}

/// An earlier update of this data directory may have ended without an installation that it had
/// staged, or that has its release and is due to be rolled back or committed. The installation
/// refuses every later update until that operation is settled, and only its own host can do it. A
/// helper of an SSH host is the one that this update has just put there: the recorded one can be
/// gone.
fn settle_earlier_updates(
    paths: &yinz_runtime::RuntimePaths,
    store: &Store,
    source: &mut Connection,
    index: usize,
) -> Result<()> {
    let installation = &store.journal.participants[index].installation;
    for (path, journal, request) in journal::updates_due(updates(store)?, installation)? {
        participant(paths, source, &store.journal, index, request)
            .and_then(|_| forget_installation(&path, journal, installation))
            .with_context(|| format!("settle update {}", path.display()))
            .non_fatal();
    }
    Ok(())
}

fn updates(store: &Store) -> Result<&Path> {
    store
        .directory
        .parent()
        .context("update journal has no parent")
}

fn forget_earlier_updates(store: &Store, installation: &Installation) -> Result<()> {
    for (path, journal, _) in journal::updates_due(updates(store)?, installation)? {
        forget_installation(&path, journal, installation)?;
    }
    Ok(())
}

fn forget_installation(
    path: &Path,
    mut journal: Journal,
    installation: &Installation,
) -> Result<()> {
    for owed in [&mut journal.left_behind, &mut journal.commit_pending] {
        owed.retain(|owed| !same_installation(&owed.installation, installation));
    }
    // The write below changes the file time.
    journal.finished_at = journal
        .finished_at
        .or_else(|| yinz_runtime::session_update::file_time(path));
    journal::atomic_json(path, &journal)
}

/// Returns whether an installation had to be staged.
fn reconcile_update_participants(
    paths: &yinz_runtime::RuntimePaths,
    store: &mut Store,
    source: &mut Connection,
    release: &update::Release,
    migration: &yinz_types::session_migration::SessionMigrationInventory,
) -> Result<bool> {
    let current: Inventory =
        serde_json::from_value(source.request(&store.journal.operation, Command::Inventory)?)
            .context("refresh update participants")?;
    release_departed_clients(store, &current.clients)?;
    inventory_update_clients(store, source, &current, release)?;
    let config = decode_configuration(paths.config(), &current.configuration)?;
    inventory_update_hosts(store, release, migration.remote_hosts.clone(), &config)?;
    prepare_update_participants(paths, store, source, release)
}

/// Clients and hosts can join while the others are staged, since the session stays open. Stage
/// them too before it is paused, repeating while each pass finds more.
fn stage_new_participants(
    paths: &yinz_runtime::RuntimePaths,
    store: &mut Store,
    source: &mut Connection,
    release: &update::Release,
) -> Result<()> {
    loop {
        // A refusal here can be momentary. The pause that follows waits for it or reports it.
        if let Ok(migration) = check_transfer(store, source) {
            store.journal.migration = Some(migration);
        }
        let migration = store
            .journal
            .migration
            .clone()
            .context("missing migration inventory")?;
        if !reconcile_update_participants(paths, store, source, release, &migration)? {
            return release_silent_clients(store, source);
        }
    }
}

/// A client that was staged early may have stopped answering while the others were. Find that out
/// before the session is paused, not while everyone waits.
fn release_silent_clients(store: &mut Store, source: &mut Connection) -> Result<()> {
    let clients: Vec<_> = store
        .journal
        .participants
        .iter()
        .filter_map(|participant| match participant.route {
            Route::Client(id) => Some(id),
            _ => None,
        })
        .collect();
    for client in clients {
        if detach_silent_client(store, source, client)? {
            store.journal.release_client(client);
            store.save()?;
        }
    }
    Ok(())
}

/// The release is resolved exactly once, before any participant is prepared.
pub(super) fn execute_release(
    paths: &yinz_runtime::RuntimePaths,
    store: &mut Store,
    source: &mut Connection,
    inventory: Inventory,
    release: update::Release,
) -> Result<()> {
    let operation = store.journal.operation.clone();
    record_source(store, &inventory)?;
    let target = update::version(&release.tag_name)?;
    anyhow::ensure!(
        release.source.is_some() || update::version(&inventory.running_version)? <= target,
        "source server is newer than the selected release; refusing downgrade"
    );
    for client in &inventory.clients {
        anyhow::ensure!(
            target.pre.is_empty() || release.source.is_some() || client.supports_update,
            "client {} does not support prerelease updates; update it manually first",
            client.id
        );
        anyhow::ensure!(
            release.source.is_none() || client.supports_source_update,
            "client {} does not support source updates; no installation was published",
            client.id
        );
    }
    store.begin_preparation(&release)?;
    let prepared = (|| {
        let migration = preflight_update(store, source)?;
        store.journal.migration = Some(migration);
        store.save()?;
        let mut installation: Installation = serde_json::from_value(participate(
            paths,
            ParticipantInvocation {
                data_dir: inventory.assets.data_dir.clone(),
                executable: inventory.executable.clone(),
                request: ParticipantRequest::Inventory,
            },
        )?)
        .context("decode server installation")?;
        installation.running_version = inventory.running_version.clone();
        store.journal.participants.push(Participant {
            installation,
            route: Route::Server,
            state: ParticipantState::Inventoried,
        });
        store.save()?;
        inventory_update_clients(store, source, &inventory, &release)?;
        let config: yinz_config::config::Config =
            decode_configuration(paths.config(), &inventory.configuration)?;
        let hosts = store
            .journal
            .migration
            .as_ref()
            .context("missing migration inventory")?
            .remote_hosts
            .clone();
        let built = pinned_build_version(&release)?;
        let mut already_current = release.source.is_none()
            && store.journal.participants.iter().all(|participant| {
                update::version(&participant.installation.running_version)
                    .is_ok_and(|running| running >= built)
                    && update::version(&participant.installation.installed_version)
                        .is_ok_and(|installed| installed >= built)
            });
        if already_current {
            for host in &hosts {
                let mut command = yinz_client::remote_sessions::ssh_command(
                    host,
                    &["yinz", "--version"],
                    &config.env,
                )?;
                let output = yinz_process::ssh::bootstrap_output(
                    &mut command,
                    Duration::from_secs(20),
                    None,
                )?;
                anyhow::ensure!(
                    output.status.success(),
                    "could not check the installed release on {host}"
                );
                let text = std::str::from_utf8(&output.stdout)
                    .context("decode remote installed version")?;
                let remote = text
                    .trim()
                    .strip_prefix("yinz ")
                    .context("unexpected remote version response")?;
                already_current &= update::version(remote)? >= built;
            }
        }
        if already_current {
            store.phase(Phase::Complete)?;
            source.request(&operation,Command::Notify{text:format!("Yinz {target} ({}) is up to date. {} legacy clients need a manual update/restart on their host to verify their running version.",release.channel.label(),store.journal.restart_required.len())})?;
            return Ok(());
        }
        inventory_update_hosts(store, &release, hosts, &config)?;
        source.request(
            &operation,
            Command::Notify {
                text: format!(
                    "Preparing Yinz {target} ({}) on {} participating installations…",
                    if release.source.is_some() {
                        "local source"
                    } else {
                        release.channel.label()
                    },
                    unique_participants(&store.journal).len()
                ),
            },
        )?;
        prepare_update_participants(paths, store, source, &release)?;
        stage_new_participants(paths, store, source, &release)
    })();
    if let Err(error) = prepared {
        store
            .journal
            .errors
            .push(format!("{}{error:#}", journal::PREPARATION_FAILED));
        recover(paths, store, source, None)?;
        return Err(error);
    }
    if store.journal.phase == Phase::Complete {
        return Ok(());
    }
    // Whether the source carried agent lifecycle tracking and will hand over its reports.
    let mut source_forwards = false;
    // Pause the session and its old plugin workers before replacing their installed
    // sources. Every installation has already staged and validated its generation.
    let publication = (|| {
        store.phase(Phase::Quiesce)?;
        source.request(
            &operation,
            Command::Notify {
                text: format!("Migrating this session to Yinz {target}…"),
            },
        )?;
        let migration = wait_for_update_preparation(store, source)?;
        // The session can have been renamed until this pause. The replacement takes the
        // current name, and a rollback gives that one back.
        store
            .journal
            .source
            .as_mut()
            .context("missing source inventory")?
            .session = migration.session_name.to_string();
        reconcile_update_participants(paths, store, source, &release, &migration)?;
        store.journal.migration = Some(migration);
        store.save()?;
        let staged = {
            let transaction = update::transaction::Transaction::open(
                &inventory.executable,
                inventory
                    .assets
                    .data_dir
                    .as_deref()
                    .unwrap_or_else(|| paths.data_dir()),
                &operation,
            )?;
            anyhow::ensure!(
                transaction.status() == update::transaction::Status::Prepared,
                "server installation is not prepared for migration"
            );
            validate_capabilities(&transaction.binary())?
        };
        store.phase(Phase::Transfer)?;
        let released = source.request(
            &operation,
            Command::ReleaseMigration {
                snapshot: store.journal.snapshot.clone(),
                forward_agent_reports: true,
                destination_pane_metadata: staged.pane_metadata,
                destination_app_panes: staged.app_panes,
            },
        )?;
        source_forwards = released["agent_reports"].as_bool() == Some(true);
        let actual: yinz_types::session_migration::SessionMigrationInventory =
            serde_json::from_value(released["inventory"].clone())
                .context("decode frozen migration inventory")?;
        // Reconcile the authoritative frozen inventory as well: completions
        // admitted during preparation may reveal another host or attachment.
        reconcile_update_participants(paths, store, source, &release, &actual)?;
        store.journal.migration = Some(actual);
        let frozen: Inventory =
            serde_json::from_value(source.request(&operation, Command::Inventory)?)
                .context("capture quiesced client configuration")?;

        for client in &inventory.clients {
            if !frozen
                .clients
                .iter()
                .any(|attached| attached.id == client.id)
                && !store.journal.disconnected_clients.contains(&client.id)
            {
                store.journal.disconnected_clients.push(client.id);
            }
        }
        // A client can also have joined after that inventory and left again.
        release_departed_clients(store, &frozen.clients)?;
        store
            .journal
            .restart_required
            .retain(|id| frozen.clients.iter().any(|client| client.id == *id));
        let original = store
            .journal
            .source
            .as_mut()
            .context("missing source inventory")?;
        original.clients = frozen.clients;
        original.configuration = frozen.configuration;
        original.themes = frozen.themes;
        store.save()?;
        require_native_support(
            &release,
            &staged,
            &store
                .journal
                .source
                .as_ref()
                .context("missing frozen clients")?
                .clients,
            &store.journal.disconnected_clients,
        )?;
        require_renamed_native_support(&store.journal, &staged)?;
        publish_participants(paths, store, source)?;
        start_replacement(store)
    })();
    let mut replacement = match publication {
        Ok(connection) => connection,
        Err(error) => {
            store
                .journal
                .errors
                .push(format!("{}{error:#}", journal::PUBLICATION_FAILED));
            recover(paths, store, source, None)?;
            return Err(error);
        },
    };
    let transfer = (|| {
        record_listener(store, &mut replacement)?;
        initialize_replacement(store, &mut replacement)?;
        record_replacement(store, &mut replacement)?;
        replacement.request(
            &operation,
            Command::RestoreClients {
                clients: store
                    .journal
                    .source
                    .as_ref()
                    .context("missing frozen clients")?
                    .clients
                    .clone(),
            },
        )?;
        let forward =
            source_forwards && replacement_replays_agent_reports(store, &mut replacement)?;
        if source_forwards && !forward {
            // The source's deferred hooks would never reach this replacement.
            forget_agent_tracking(store, TrackingLoss::LegacyReplacement)?;
        }
        let mapping = serde_json::from_value(replacement.request(
            &operation,
            Command::AdoptMigration {
                snapshot: store.journal.snapshot.clone(),
            },
        )?)
        .context("decode acknowledged pane adoption")?;
        store.journal.mapping = Some(mapping);
        store.save()?;
        let recovery_name = format!(".retired-{}", operation);
        source.rename(&operation, &recovery_name)?;
        if forward {
            forward_agent_reports(&operation, source, &mut replacement)
                .context("hand the source's agent reports to the replacement")?;
        }
        let session = store
            .journal
            .source
            .as_ref()
            .context("missing source inventory")?
            .session
            .clone();
        replacement.rename(&operation, &session)?;
        store.phase(Phase::Reconnect)?;
        store.journal.handoff_committed = true;
        store.save()?;
        let plugins = replacement.request(&operation, Command::FinishMigration)
            .context("migrated plugins require repair; the destination remains active and installation backups are retained");
        // Finish can expose a plugin load error after the
        // irreversible handoff. Reconnect clients so they can repair that live
        // destination, while retaining the failed readiness obligation.
        let clients = reconnect_clients(store, source, &mut replacement);
        notify_plugin_repair(&mut replacement, &operation, &plugins);
        plugins?;
        clients?;
        Ok(())
    })();
    if let Err(error) = transfer {
        store
            .journal
            .errors
            .push(format!("{}{error:#}", journal::HANDOFF_FAILED));
        store.save()?;
        if store.journal.phase == Phase::Reconnect {
            // Once clients are rendering the replacement, reversing ownership could
            // discard fresh input. Keep the working owner and backups for recovery.
            store.phase(Phase::RecoveryRequired)?;
        } else {
            recover(paths, store, source, Some(&mut replacement))?;
        }
        return Err(error);
    }
    commit(paths, store, Some(source), &mut replacement)
}

/// Refuse before publication when the staged image could not restart a native window that takes
/// part, so nothing is published for an update that would strand it.
///
/// - A native window's successor runs the published image and must attest its source identity
///   at readiness (#259), so a pinned source that predates native source updates is refused.
/// - A remote native window (#260) restarts against its SSH target, which only an image with
///   remote native resume admits, so a staged image without it is refused on every channel.
///
/// This judges the server's staged image, the same release or pinned source each participating
/// client installation stages. A remote window's installation stages it on the window's own
/// host; installations on a different architecture are not validated here.
pub(super) fn require_native_support(
    release: &update::Release,
    staged: &yinz_types::session_update::Capabilities,
    clients: &[yinz_types::session_update::Client],
    disconnected: &[ClientId],
) -> Result<()> {
    let mut native = clients
        .iter()
        .filter(|client| client.native_update && !disconnected.contains(&client.id));
    if !staged.native_remote_resume
        && let Some(client) = native.clone().find(|client| client.native_remote)
    {
        bail!(
            "the staged release cannot restart remote native window client {}: it predates \
             remote native updates; no installation was published. Close or detach that \
             remote window, or update to a release or source that includes remote native \
             updates, then retry",
            client.id
        );
    }
    if release.source.is_none() || staged.native_source_update {
        return Ok(());
    }
    match native.next() {
        Some(client) => bail!(
            "the pinned source cannot restart native window client {}: it predates native \
             source updates; no installation was published",
            client.id
        ),
        None => Ok(()),
    }
}

/// Refuse before publication when the staged image would not restart the native windows of a
/// session that was renamed while its update was staged. Release updates only go forward to
/// images that do, but a pinned source can be older.
pub(super) fn require_renamed_native_support(
    journal: &Journal,
    staged: &yinz_types::session_update::Capabilities,
) -> Result<()> {
    let source = journal
        .source
        .as_ref()
        .context("missing source inventory")?;
    if staged.renamed_native_restart || public_socket(journal) == journal.source_socket {
        return Ok(());
    }
    match source.clients.iter().find(|client| client.native_update) {
        Some(client) => bail!(
            "the staged release cannot restart native window client {} in a session that was \
             renamed while its update was staged; no installation was published. Start the \
             update again",
            client.id
        ),
        None => Ok(()),
    }
}

/// Remove the temporary directories of the helpers on SSH hosts. The outcome of the update is
/// decided, and nothing uses them again, so one that cannot be removed is only recorded.
pub(super) fn cleanup_remote_helpers(
    paths: &yinz_runtime::RuntimePaths,
    store: &mut Store,
) -> Result<()> {
    if store
        .journal
        .remote_helpers
        .iter()
        .all(|helper| helper.cleaned)
    {
        return Ok(());
    }
    let environment = store
        .journal
        .source
        .as_ref()
        .context("missing source configuration")
        .and_then(|source| decode_configuration(paths.config(), &source.configuration))
        .map(|config| config.env);
    for index in 0..store.journal.remote_helpers.len() {
        let helper = &store.journal.remote_helpers[index];
        if helper.cleaned {
            continue;
        }
        let removed = match &environment {
            Ok(environment) => transport::remove_remote_helper(
                &helper.host,
                &helper.directory,
                &store.journal.operation,
                environment,
            ),
            Err(error) => Err(anyhow!("{error:#}")),
        };
        match removed {
            Ok(()) => store.journal.remote_helpers[index].cleaned = true,
            Err(error) => {
                let leftover = format!(
                    "The temporary directory {} on SSH host {} could not be removed",
                    helper.directory.display(),
                    helper.host
                );
                log::error!("{leftover}: {error:#}");
                // A later attempt can fail for another reason.
                if !store
                    .journal
                    .errors
                    .iter()
                    .any(|error| error.starts_with(&leftover))
                {
                    store.journal.errors.push(format!("{leftover}: {error:#}"));
                }
            },
        }
        store.save()?;
    }
    Ok(())
}

pub(super) fn publish_participants(
    paths: &yinz_runtime::RuntimePaths,
    store: &mut Store,
    source: &mut Connection,
) -> Result<()> {
    let operation = store.journal.operation.clone();
    let mut acknowledged = Vec::new();
    while let Some(index) = unique_participants(&store.journal)
        .into_iter()
        .find(|index| store.journal.participants[*index].state != ParticipantState::Published)
    {
        let route = store.journal.participants[index].route.clone();
        if let Route::Client(client) = route {
            // Once it is asked to publish, a client that leaves or falls silent keeps the update
            // from ending.
            let silent = detach_silent_client(store, source, client)?;
            let current: Inventory =
                serde_json::from_value(source.request(&operation, Command::Inventory)?)
                    .context("check a client before its publication")?;
            if (silent || !current.clients.iter().any(|current| current.id == client))
                && store.journal.release_client(client)
            {
                store.save()?;
                continue;
            }
            acknowledged.push(client);
        }
        set_installation_state(&mut store.journal, index, ParticipantState::Publishing);
        store.save()?;
        participant(
            paths,
            source,
            &store.journal,
            index,
            ParticipantRequest::Publish {
                operation: operation.clone(),
            },
        )?;
        set_installation_state(&mut store.journal, index, ParticipantState::Published);
        store.save()?;
    }
    // Shared installations prepare once, but each client must acknowledge its
    // own published operation before it accepts a restart request. A client
    // that published its own installation above has already acknowledged it.
    let sharing: Vec<_> = store
        .journal
        .participants
        .iter()
        .filter_map(|participant| match participant.route {
            Route::Client(id)
                if !acknowledged.contains(&id)
                    && !store.journal.disconnected_clients.contains(&id) =>
            {
                Some(id)
            },
            _ => None,
        })
        .collect();
    for client in sharing {
        // Its installation is published either way, so nothing depends on this client.
        if !detach_silent_client(store, source, client)? {
            let published = client_participant(
                source,
                &operation,
                client,
                ParticipantRequest::Publish {
                    operation: operation.clone(),
                },
            );
            match published {
                Ok(_) => continue,
                Err(_) if client_lost(store, source, client).unwrap_or(false) => {},
                Err(error) => return Err(error),
            }
        }
        store.journal.release_client(client);
        store.save()?;
    }
    Ok(())
}

fn unique_participants(journal: &Journal) -> Vec<usize> {
    let mut seen = std::collections::HashSet::new();
    journal
        .participants
        .iter()
        .enumerate()
        .filter_map(|(i, p)| {
            seen.insert((
                p.installation.host.clone(),
                p.installation.executable.clone(),
                p.installation.data_dir.clone(),
            ))
            .then_some(i)
        })
        .collect()
}

fn participant(
    paths: &yinz_runtime::RuntimePaths,
    source: &mut Connection,
    journal: &Journal,
    index: usize,
    request: ParticipantRequest,
) -> Result<serde_json::Value> {
    let p = &journal.participants[index];
    match &p.route {
        Route::Server => participate(
            paths,
            ParticipantInvocation {
                data_dir: Some(p.installation.data_dir.clone()),
                executable: p.installation.executable.clone(),
                request,
            },
        ),
        Route::Client(id) => client_participant(source, &journal.operation, *id, request),
        Route::Remote { host, helper, .. } => {
            let config: yinz_config::config::Config = decode_configuration(
                paths.config(),
                &journal
                    .source
                    .as_ref()
                    .context("missing source configuration")?
                    .configuration,
            )?;
            transport::remote_participant(
                host,
                helper,
                &ParticipantInvocation {
                    data_dir: Some(p.installation.data_dir.clone()),
                    executable: p.installation.executable.clone(),
                    request,
                },
                &config.env,
            )
        },
    }
}

fn rollback_participant(
    paths: &yinz_runtime::RuntimePaths,
    source: &mut Connection,
    store: &Store,
    index: usize,
) -> Result<serde_json::Value> {
    let participant = &store.journal.participants[index];
    let request = ParticipantRequest::Rollback {
        operation: store.journal.operation.clone(),
        prepare_unconfirmed: participant.state.prepare_unconfirmed(),
    };
    if !matches!(participant.route, Route::Client(_)) {
        return self::participant(paths, source, &store.journal, index, request);
    }
    if store.journal.participants.iter().any(|candidate| {
        matches!(candidate.route, Route::Server)
            && candidate.installation.host == participant.installation.host
    }) {
        return participate(
            paths,
            ParticipantInvocation {
                executable: participant.installation.executable.clone(),
                data_dir: Some(participant.installation.data_dir.clone()),
                request,
            },
        );
    }
    // A restarted source assigns fresh client IDs. An attachment ID or a resume
    // claim alone is not proof that it can recover this installation.
    let current: Inventory =
        serde_json::from_value(source.request(&store.journal.operation, Command::Inventory)?)
            .context("locate connected rollback participants")?;
    enum FailedRequest {
        Inventory,
        Rollback,
        Disconnected,
    }
    let mut failed_probes = Vec::new();
    for client in current
        .clients
        .iter()
        .filter(|client| client.supports_update)
    {
        // The session can still be paused, and every installation asks every client.
        let answers = client_answers(store, source, client.id)?;
        let identity = if answers {
            client_participant(
                source,
                &store.journal.operation,
                client.id,
                ParticipantRequest::Inventory,
            )
        } else {
            Err(anyhow!("it does not answer"))
        }
        .and_then(|value| {
            serde_json::from_value::<Installation>(value)
                .context("decode rollback participant identity")
        });
        let (error, request_kind) = match identity {
            Ok(identity) if same_installation(&identity, &participant.installation) => {
                match client_participant(
                    source,
                    &store.journal.operation,
                    client.id,
                    request.clone(),
                ) {
                    Ok(value) => return Ok(value),
                    Err(error) => (error, FailedRequest::Rollback),
                }
            },
            Ok(_) => continue,
            Err(error) => (error, FailedRequest::Inventory),
        };
        let failure = if matches!(
            error.to_string().as_str(),
            yinz_types::update_client::DISCONNECTED_CLIENT | "update participant has disconnected"
        ) {
            FailedRequest::Disconnected
        } else {
            request_kind
        };
        failed_probes.push((client.id, failure, error));
    }
    anyhow::ensure!(
        !failed_probes.is_empty(),
        "no reachable client for installation {}. Reconnect its client and retry recovery",
        participant.installation.executable.display()
    );

    // A client can leave after its request was queued. Some servers return a
    // timeout in that case. Check presence once before choosing retry advice.
    let mut details = Vec::new();
    let latest = if failed_probes
        .iter()
        .any(|(_, failure, _)| !matches!(failure, FailedRequest::Disconnected))
    {
        match source
            .request(&store.journal.operation, Command::Inventory)
            .and_then(|value| {
                serde_json::from_value::<Inventory>(value).context("decode current attachments")
            }) {
            Ok(inventory) => Some(inventory),
            Err(error) => {
                details.push(format!("could not recheck attached clients: {error:#}"));
                None
            },
        }
    } else {
        None
    };
    let mut matching_client_replied = false;
    let mut unidentified = false;
    let mut departed = false;
    for (id, mut failure, error) in failed_probes {
        if latest
            .as_ref()
            .is_some_and(|inventory| !inventory.clients.iter().any(|client| client.id == id))
        {
            failure = FailedRequest::Disconnected;
        }
        match failure {
            FailedRequest::Disconnected => {
                departed = true;
                details.push(format!("client {id}: {error:#} (no longer attached)"));
            },
            FailedRequest::Inventory => {
                unidentified = true;
                details.push(format!(
                    "could not identify the installation for client {id}: {error:#}"
                ));
            },
            FailedRequest::Rollback => {
                matching_client_replied = true;
                details.push(format!("client {id}: {error:#}"));
            },
        }
    }
    if !matching_client_replied {
        if unidentified {
            details.push(
                "If a client update is still running, wait for it to finish and retry recovery"
                    .into(),
            );
        }
        if departed {
            details.push("Reconnect its client and retry recovery".into());
        }
    }
    bail!(
        "rollback failed for {}: {}",
        participant.installation.executable.display(),
        details.join("; ")
    )
}

fn client_participant(
    source: &mut Connection,
    operation: &str,
    client: ClientId,
    request: ParticipantRequest,
) -> Result<serde_json::Value> {
    let token = uuid::Uuid::new_v4().to_string();
    let mut request = Request {
        token: token.clone(),
        request: ClientRequest::Participant(request),
    };
    let deadline = Instant::now() + Duration::from_secs(15 * 60);
    loop {
        let result: ClientReply =
            serde_json::from_value(source.request(operation, Command::Client { client, request })?)
                .context("decode client participant result")?;
        match result {
            ClientReply::Participant(value) => return Ok(value),
            ClientReply::Pending => {},
            _ => bail!("unexpected client participant response"),
        }
        anyhow::ensure!(
            Instant::now() < deadline,
            "client preparation timed out; inspect participant journal"
        );
        std::thread::park_timeout(Duration::from_millis(50));
        request = Request {
            token: uuid::Uuid::new_v4().to_string(),
            request: ClientRequest::Poll {
                token: token.clone(),
            },
        };
    }
}

fn start_replacement(store: &Store) -> Result<Connection> {
    let source = store
        .journal
        .source
        .as_ref()
        .context("missing source inventory")?;
    start_server_at(&source.executable, &store.journal.replacement_socket)
}

pub(super) fn start_server_at(executable: &Path, socket: &Path) -> Result<Connection> {
    use std::os::unix::process::CommandExt;
    // Capability negotiation is not an occupancy check: a legacy server or
    // unrelated listener still owns its endpoint even if it cannot answer us.
    match yinz_ipc::consts::ipc_connect(socket) {
        Ok(_) => bail!(
            "private update endpoint is already occupied: {}",
            socket.display()
        ),
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
            ) => {},
        Err(error) => return Err(error).context("inspect private update endpoint ownership"),
    }
    let mut child = Process::new(executable)
        .arg("--server")
        .arg(socket)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .process_group(0)
        .spawn()
        .context("start private replacement server")?;
    let deadline = Instant::now() + Duration::from_secs(60);
    let connection = loop {
        if let Ok(connection) = Connection::connect(socket) {
            break connection;
        }
        if let Some(status) = child.try_wait().context("check replacement launcher")? {
            anyhow::ensure!(status.success(), "replacement server launcher failed");
        }
        anyhow::ensure!(
            Instant::now() < deadline,
            "replacement server did not become ready"
        );
        std::thread::park_timeout(Duration::from_millis(20));
    };
    Ok(connection)
}

/// Startup assets for a server that adopts this operation's frozen session, whether the
/// replacement or a recreated source rolling back.
///
/// The window size comes from the frozen migration inventory. The source's own assets hold the
/// size its first client had at startup, which no later resize updates; a server bootstrapped
/// at that size rebuilt every tab into the wrong screen. Older sources do not record a size,
/// and fall back to it.
pub(super) fn replacement_assets(
    journal: &Journal,
) -> Result<yinz_types::input::cli_assets::CliAssets> {
    let source = journal
        .source
        .as_ref()
        .context("missing source inventory")?;
    let mut assets = source.assets.clone();
    assets.update_configuration = Some(
        source
            .configuration
            .as_str()
            .context("missing effective configuration")?
            .to_owned(),
    );
    assets.update_themes = source.themes.clone();
    assets.configuration_options = None;
    assets.layout = None;
    assets.update_target = Some(journal.operation.clone());
    assets.update_source_session = Some(source.session.clone().into());
    assets.supports_in_place_update = false;
    assets.supports_source_update = false;
    if let Some(size) = journal
        .migration
        .as_ref()
        .and_then(|migration| migration.display_size)
        .filter(|size| size.rows > 0 && size.cols > 0)
    {
        assets.terminal_window_size = size;
    }
    Ok(assets)
}

fn initialize_replacement(store: &Store, connection: &mut Connection) -> Result<()> {
    connection.initialize(replacement_assets(&store.journal)?)?;
    let ready: Inventory =
        serde_json::from_value(connection.request(&store.journal.operation, Command::Inventory)?)
            .context("check private replacement initialization")?;
    anyhow::ensure!(
        ready.running_version
            == pinned_build_version(
                &serde_json::from_value::<update::Release>(
                    store.journal.release.clone().context("missing release")?
                )
                .context("decode pinned release")?
            )?
            .to_string(),
        "replacement server is not running the staged release"
    );
    Ok(())
}

fn reconnect_clients(
    store: &mut Store,
    source: &mut Connection,
    replacement: &mut Connection,
) -> Result<()> {
    let operation = store.journal.operation.clone();
    let inventory = store
        .journal
        .source
        .clone()
        .context("missing source inventory")?;
    // Owned, so a native restart can record its prepared record while the loop runs.
    let migration = store
        .journal
        .migration
        .clone()
        .context("missing migration inventory")?;
    let mapping = store
        .journal
        .mapping
        .clone()
        .context("missing adoption mapping")?;
    let current: Inventory =
        serde_json::from_value(replacement.request(&operation, Command::Inventory)?)
            .context("read replacement clients")?;
    let mut expected = Vec::new();
    // Native windows that refused while still attached, with their refusals; each reconnects
    // itself to the replacement as a participant, a valid CURRENT for `--resume-client`.
    let mut refused: Vec<(ClientId, String)> = Vec::new();
    for client in &inventory.clients {
        if current.clients.iter().any(|c| {
            c.resumed
                .as_ref()
                .is_some_and(|(op, old)| op == &operation && *old == client.id)
        }) {
            if !store.journal.restarted_clients.contains(&client.id) {
                store.journal.restarted_clients.push(client.id);
            }
            store.journal.restart_required.retain(|id| *id != client.id);
            continue;
        }
        let attempted = store.journal.restart_attempted.contains(&client.id);
        if !attempted && store.journal.disconnected_clients.contains(&client.id) {
            continue;
        }
        let focus = migration
            .clients
            .iter()
            .find(|focus| focus.client_id == client.id);
        let target = SessionConnection {
            name: Some(inventory.session.clone().into()),
            tab_position: focus
                .and_then(|f| f.tab_id)
                .and_then(|id| migration.tabs.iter().position(|tab| tab.tab_id == id))
                .map(|i| yinz_types::internal_ids::TabNumber::new(i as u32 + 1)),
            pane_id: focus.and_then(|f| f.pane_id).and_then(|id| {
                mapping
                    .panes
                    .iter()
                    .find(|(old, _)| *old == id)
                    .map(|(_, new)| *new)
            }),
            ..Default::default()
        };
        if !client.supports_update {
            source.request(
                &operation,
                Command::LegacyReconnect {
                    client: client.id,
                    target,
                },
            )?;
            continue;
        }
        let attached: Inventory =
            serde_json::from_value(source.request(&operation, Command::Inventory)?)
                .context("inspect client before restart")?;
        if !attached
            .clients
            .iter()
            .any(|current| current.id == client.id)
        {
            if attempted {
                // Exec can disconnect before its acknowledgement reaches the
                // coordinator. The old process may also be attached to the new
                // server after exec failed. Neither proves readiness.
                expected.push(client.id);
                store
                    .journal
                    .disconnected_clients
                    .retain(|id| *id != client.id);
            } else {
                store.journal.disconnected_clients.push(client.id);
            }
            continue;
        }
        let participant = store
            .journal
            .participants
            .iter()
            .find(|p| matches!(p.route,Route::Client(id) if id==client.id))
            .context("missing prepared client")?;
        let executable = participant.installation.executable.clone();
        if !attempted {
            store.journal.restart_attempted.push(client.id);
        }
        if !store.journal.restart_required.contains(&client.id) {
            store.journal.restart_required.push(client.id);
        }
        // Persist uncertainty before sending the request: a lost reply must
        // never turn this client into an ordinary disconnected participant.
        store.save()?;
        if client.native_update {
            let restarted = restart_native(
                store,
                source,
                Some(&mut *replacement),
                client.id,
                client.id,
                executable,
                target,
            );
            if let Err(error) = restarted {
                let still_attached: Inventory =
                    serde_json::from_value(source.request(&operation, Command::Inventory)?)
                        .context("check failed native restart client")?;
                if still_attached.clients.iter().any(|c| c.id == client.id) {
                    log::warn!("native client {} refused restart: {error:#}", client.id);
                    store.journal.errors.push(format!(
                        "Native client {} refused restart: {error:#}",
                        client.id
                    ));
                    refused.push((client.id, format!("{error:#}")));
                    store.save()?;
                    continue;
                }
            }
            expected.push(client.id);
            continue;
        }
        let result = source.request(
            &operation,
            Command::Client {
                client: client.id,
                request: Request {
                    token: uuid::Uuid::new_v4().to_string(),
                    request: ClientRequest::Restart {
                        native: None,
                        operation: operation.clone(),
                        source_client: client.id,
                        executable,
                        target,
                    },
                },
            },
        );
        match result {
            Ok(value) => {
                anyhow::ensure!(
                    matches!(
                        serde_json::from_value::<ClientReply>(value)
                            .context("decode restart acknowledgement")?,
                        ClientReply::Restarting
                    ),
                    "unexpected restart acknowledgement"
                );
                expected.push(client.id);
            },
            Err(error) => {
                let still_attached: Inventory =
                    serde_json::from_value(source.request(&operation, Command::Inventory)?)
                        .context("check failed restart client")?;
                if still_attached.clients.iter().any(|c| c.id == client.id) {
                    return Err(error
                        .context("capable client refused restart; installation backup retained"));
                }
                expected.push(client.id);
            },
        }
    }
    store.save()?;
    #[cfg(not(test))]
    let ready_timeout = Duration::from_secs(60);
    #[cfg(test)]
    let ready_timeout = CLIENT_READY_TIMEOUT.get();
    let deadline = Instant::now() + ready_timeout;
    while !expected.is_empty() {
        let current: Inventory =
            serde_json::from_value(replacement.request(&operation, Command::Inventory)?)
                .context("read replacement readiness")?;
        expected.retain(|id| {
            let ready = current.clients.iter().any(|client| {
                client
                    .resumed
                    .as_ref()
                    .is_some_and(|(op, source)| op == &operation && source == id)
            });
            if ready {
                if !store.journal.restarted_clients.contains(id) {
                    store.journal.restarted_clients.push(*id);
                }
                store
                    .journal
                    .restart_required
                    .retain(|pending| pending != id);
            }
            !ready
        });
        store.save()?;
        if Instant::now() >= deadline {
            break;
        }
        std::thread::park_timeout(Duration::from_millis(50));
    }
    expected.extend(refused.iter().map(|(id, _)| *id));
    if !expected.is_empty() {
        for id in &expected {
            if !store.journal.restart_required.contains(id) {
                store.journal.restart_required.push(*id);
            }
        }
        store.save()?;
        bail!(
            "{} capable clients did not acknowledge replacement readiness (original IDs: {:?}); repair/reconnect those clients, then use `yinz update --resume-client ORIGINAL_ID --client CURRENT_ID --session SESSION` on the server host with its original --data-dir; backups retained{}",
            expected.len(),
            expected.iter().map(|id| id.get()).collect::<Vec<_>>(),
            native_refusals(&refused)
        );
    }
    Ok(())
}

/// The reasons native windows gave for refusing their restart, for the readiness failure. A
/// retry repeats a refusal whose cause is unchanged, so the user sees each one.
fn native_refusals(refused: &[(ClientId, String)]) -> String {
    if refused.is_empty() {
        return String::new();
    }
    let reasons: String = refused
        .iter()
        .map(|(id, reason)| format!("\n  native client {}: {reason}", id.get()))
        .collect();
    format!(
        "\nNative windows refused the restart and reconnected without updating; resolve each \
         reason before retrying it, since a retry repeats an unchanged refusal:{reasons}"
    )
}

/// Restart a native participant window in two phases (#257): it prepares its bound record
/// before any grant exists, so the destination's attempt lifetime starts only after the slow
/// source work. `client` is the attachment `via` serves; `original` is the source client the
/// replacement restores. The grant comes from `issuer`, or from `via` when it is the
/// replacement itself.
fn restart_native(
    store: &mut Store,
    via: &mut Connection,
    issuer: Option<&mut Connection>,
    client: ClientId,
    original: ClientId,
    executable: PathBuf,
    target: SessionConnection,
) -> Result<()> {
    let operation = store.journal.operation.clone();
    let record = store.journal.native_record(original);
    let prepared: ClientReply = serde_json::from_value(via.request(
        &operation,
        Command::Client {
            client,
            request: Request {
                token: uuid::Uuid::new_v4().to_string(),
                request: ClientRequest::Restart {
                    native: Some(yinz_types::update_client::NativeRestart { record }),
                    operation: operation.clone(),
                    source_client: original,
                    executable,
                    target,
                },
            },
        },
    )?)
    .context("decode native restart preparation")?;
    let ClientReply::NativePrepared { record } = prepared else {
        bail!("unexpected native restart preparation reply");
    };
    store.journal.record_native(original, record);
    store.save()?;
    let grant = Command::NativeGrant { client: original };
    let grant = match issuer {
        Some(issuer) => issuer.request(&operation, grant),
        None => via.request(&operation, grant),
    }
    .context("obtain a native grant from the replacement")?;
    let grant: yinz_types::update_client::NativeGrant =
        serde_json::from_value(grant).context("decode native grant")?;
    let launched: ClientReply = serde_json::from_value(via.request(
        &operation,
        Command::Client {
            client,
            request: Request {
                token: uuid::Uuid::new_v4().to_string(),
                request: ClientRequest::NativeLaunch {
                    operation: operation.clone(),
                    source_client: original,
                    grant,
                },
            },
        },
    )?)
    .context("decode native launch acknowledgement")?;
    anyhow::ensure!(
        matches!(launched, ClientReply::Restarting),
        "unexpected native launch acknowledgement"
    );
    Ok(())
}

fn server_identity(inventory: &Inventory) -> yinz_types::session_update::ServerIdentity {
    yinz_types::session_update::ServerIdentity {
        server_pid: inventory.server_pid,
        server_instance: inventory.server_instance.clone(),
    }
}

fn source_identity(store: &Store) -> Result<yinz_types::session_update::ServerIdentity> {
    store
        .journal
        .recovery_source_identity
        .clone()
        .or_else(|| store.journal.source.as_ref().map(server_identity))
        .context("missing source process incarnation")
}

/// A server that the journal names.
#[derive(Clone, Debug)]
struct RecordedServer {
    identity: yinz_types::session_update::ServerIdentity,
    incarnation: Option<yinz_types::session_migration::ProcessIncarnation>,
}

/// The server that has the source's terminals: the original one, or the one that a recovery
/// started in its place.
fn source_server(store: &Store) -> Result<RecordedServer> {
    let journal = &store.journal;
    Ok(RecordedServer {
        identity: source_identity(store)?,
        incarnation: if journal.recovery_source_identity.is_some() {
            journal.recovery_source_incarnation.clone()
        } else {
            journal.source_incarnation.clone()
        },
    })
}

fn replacement_server(store: &Store) -> Option<RecordedServer> {
    Some(RecordedServer {
        identity: store.journal.replacement_identity.clone()?,
        incarnation: store.journal.replacement_incarnation.clone(),
    })
}

/// What tells the process of a server that has just answered from a later one. Without it, a
/// reused pid keeps a recovery waiting, so a failure is only logged.
fn read_incarnation(
    identity: &yinz_types::session_update::ServerIdentity,
) -> Option<yinz_types::session_migration::ProcessIncarnation> {
    yinz_process::liveness::incarnation(identity.server_pid)
        .context("identify the process of an update server")
        .to_log()
        .ok()
}

fn record_source(store: &mut Store, inventory: &Inventory) -> Result<()> {
    store.journal.source_incarnation =
        read_incarnation(&server_identity(inventory)).or(store.journal.source_incarnation.take());
    store.journal.source = Some(inventory.clone());
    store.save()
}

/// A missing or exited process cannot retain ownership, nor can one whose pid another process
/// has. Without a recorded incarnation, a live PID may have been reused and is never authority
/// to signal or steal its terminals.
fn ensure_process_dead(server: &RecordedServer) -> Result<()> {
    let pid = server.identity.server_pid;
    anyhow::ensure!(
        yinz_process::liveness::incarnation_has_exited(pid, server.incarnation.as_ref())?,
        "recorded server pid {pid} is still present or reused; its incarnation must be inspected \
         before recovery"
    );
    Ok(())
}

fn initialize_recovery_source(store: &Store, source: &mut Connection) -> Result<()> {
    let operation = &store.journal.operation;
    verify_identity(source, operation, &source_identity(store)?)?;
    let identity = source.request(operation, Command::Identity)?;
    let original = store
        .journal
        .source
        .as_ref()
        .context("missing original source configuration")?;
    if identity
        .get("initialized")
        .and_then(serde_json::Value::as_bool)
        != Some(true)
    {
        source.initialize(replacement_assets(&store.journal)?)?;
    }
    let initialized: Inventory =
        serde_json::from_value(source.request(operation, Command::Inventory)?)
            .context("inspect recovered source initialization")?;
    anyhow::ensure!(
        initialized.running_version == original.running_version,
        "recovery server is not the original release"
    );
    anyhow::ensure!(
        initialized.assets.update_target.as_deref() == Some(operation),
        "recovery source belongs to another operation"
    );
    if !store.journal.source_restored {
        source.request(
            operation,
            Command::RestoreClients {
                clients: original.clients.clone(),
            },
        )?;
    }
    Ok(())
}

/// Finish without a client or SSH host installation that could not be rolled back, if nothing in
/// it ever changed. Returns false if it may have been published, which only its rollback can
/// settle.
fn leave_behind(journal: &mut Journal, index: usize, error: &anyhow::Error) -> bool {
    let participant = journal.participants[index].clone();
    if matches!(participant.route, Route::Server) || !participant.unpublished() {
        return false;
    }
    journal
        .participants
        .retain(|other| !same_installation(&other.installation, &participant.installation));
    journal.errors.push(format!(
        "The installation {} on {} was not changed, but may still hold files staged for this \
         update, which its next update discards: {error:#}",
        participant.installation.executable.display(),
        participant.place(),
    ));
    journal.left_behind.push(participant);
    true
}

/// Roll back what can be reached without the source session, and record the rest as errors.
fn roll_back_without_source(paths: &yinz_runtime::RuntimePaths, store: &mut Store) -> Result<()> {
    let operation = store.journal.operation.clone();
    let server_host = store.journal.server_host().map(str::to_owned);
    let config = decode_configuration(
        paths.config(),
        &store
            .journal
            .source
            .as_ref()
            .context("missing source configuration")?
            .configuration,
    )?;
    let mut failures = Vec::new();
    for index in unique_participants(&store.journal).into_iter().rev() {
        let participant = &store.journal.participants[index];
        if participant.state.rollback_complete() {
            continue;
        }
        let request = ParticipantRequest::Rollback {
            operation: operation.clone(),
            prepare_unconfirmed: participant.state.prepare_unconfirmed(),
        };
        let invocation = ParticipantInvocation {
            executable: participant.installation.executable.clone(),
            data_dir: Some(participant.installation.data_dir.clone()),
            request,
        };
        let result=match &participant.route {
            Route::Remote{host,helper,..}=>transport::remote_participant(host,helper,&invocation,&config.env),
            Route::Server=>participate(paths, invocation),
            Route::Client(_) if server_host.as_ref()==Some(&participant.installation.host)=>participate(paths, invocation),
            Route::Client(_)=>Err(anyhow!("remote client installation {} on {} is disconnected; its rollback receipt remains pending",participant.installation.executable.display(),participant.installation.host)),
        };
        match result {
            Ok(_) => {
                set_installation_state(&mut store.journal, index, ParticipantState::RolledBack)
            },
            Err(error) if leave_behind(&mut store.journal, index, &error) => {},
            Err(error) => failures.push(format!("{error:#}")),
        }
        store.save()?;
    }
    store.journal.errors.extend(failures);
    Ok(())
}

/// Whether an update that staged installations never began to take the source's terminals. If
/// that source exits, no session is left to recreate or to hand anything back to.
fn nothing_released(store: &Store) -> bool {
    let journal = &store.journal;
    !matches!(
        journal.phase,
        Phase::Discover | Phase::Complete | Phase::Failed
    ) && !journal.handoff_committed
        && journal.replacement_identity.is_none()
        && journal.recovery_source_identity.is_none()
        && !journal.snapshot.exists()
}

fn source_exited(store: &Store) -> bool {
    source_server(store)
        .and_then(|server| ensure_process_dead(&server))
        .is_ok()
}

/// End the update of a session that was quit, or whose server died, while installations were
/// staged. Nothing was published, so an installation that only its lost client could reach, or
/// whose SSH host no longer answers, still has its old release and does not keep the update open.
fn abandon_exited_source(paths: &yinz_runtime::RuntimePaths, store: &mut Store) -> Result<()> {
    store.phase(Phase::Recovering)?;
    let result = (|| {
        roll_back_without_source(paths, store)?;
        anyhow::ensure!(
            store
                .journal
                .participants
                .iter()
                .all(|participant| participant.state.rollback_complete()),
            "the session exited before its terminals were transferred, and its staged \
             installations still require recovery: {}",
            store.journal.errors.join("; ")
        );
        cleanup_remote_helpers(paths, store)?;
        store.journal.errors.push(
            "The session exited before its terminals were transferred; no installation was \
             changed"
                .into(),
        );
        store.phase(Phase::Failed)
    })();
    if result.is_err() {
        store.phase(Phase::RecoveryRequired)?;
    }
    result
}

/// Recover a source which died after its full frozen snapshot became durable,
/// while the coordinator still has authority to roll the installation back.
fn recreate_source(paths: &yinz_runtime::RuntimePaths, store: &mut Store) -> Result<Connection> {
    anyhow::ensure!(
        !store.journal.handoff_committed,
        "cannot cold-roll back a committed handoff"
    );
    anyhow::ensure!(!store.journal.source_restored,"the restored source already resumed input; use normal session recovery instead of replaying its stale update snapshot");
    ensure_process_dead(&source_server(store)?)?;
    store.phase(Phase::Recovering)?;
    let operation = store.journal.operation.clone();
    let mut destination = locate_server(store, true)?;
    if let Some(destination) = destination.as_mut() {
        let identity = destination.request(&operation, Command::Identity)?;
        if identity
            .get("initialized")
            .and_then(serde_json::Value::as_bool)
            == Some(true)
        {
            anyhow::ensure!(
                identity
                    .get("update_operation")
                    .and_then(serde_json::Value::as_str)
                    == Some(&operation),
                "replacement belongs to another update"
            );
            let public_owner = Connection::connect(&public_socket(&store.journal))
                .ok()
                .and_then(|mut connection| query_identity(&mut connection, &operation).ok());
            if public_owner.as_ref() == store.journal.replacement_identity.as_ref() {
                destination.rename(&operation, &replacement_name(&operation))?;
            }
            destination.request(&operation, Command::AbortMigration)?;
        }
    } else if let Some(replacement) = replacement_server(store) {
        ensure_process_dead(&replacement)?;
    }
    release_cold_snapshot(store)?;
    forget_agent_tracking(store, TrackingLoss::ColdRecovery)?;
    roll_back_without_source(paths, store)?;
    anyhow::ensure!(
        store
            .journal
            .participants
            .iter()
            .filter(|participant| matches!(participant.route, Route::Server))
            .all(|participant| participant.state.rollback_complete()),
        "source installation could not be restored; terminal snapshot retained"
    );
    let socket = store
        .journal
        .source_socket
        .with_file_name(format!(".rollback-{operation}"));
    anyhow::ensure!(
        Connection::connect(&socket).is_err(),
        "a different server occupies the recovery endpoint"
    );
    let executable = store
        .journal
        .source
        .as_ref()
        .context("missing source executable")?
        .executable
        .clone();
    let mut recovery = start_server_at(&executable, &socket)?;
    let identity = query_identity(&mut recovery, &operation)?;
    store.journal.recovery_source_incarnation = read_incarnation(&identity);
    store.journal.recovery_source_identity = Some(identity);
    for client in &store
        .journal
        .source
        .as_ref()
        .context("missing original clients")?
        .clients
    {
        if !store.journal.disconnected_clients.contains(&client.id) {
            store.journal.disconnected_clients.push(client.id);
        }
    }
    store.save()?;
    initialize_recovery_source(store, &mut recovery)?;
    Ok(recovery)
}

/// The snapshot of this very transfer.
fn read_own_snapshot(
    store: &Store,
) -> Result<yinz_types::session_migration::SessionMigrationSnapshot> {
    let snapshot = read_recovery_snapshot(&store.journal.snapshot)?;
    anyhow::ensure!(
        snapshot.operation == store.journal.operation
            && snapshot.format == yinz_types::session_migration::SESSION_MIGRATION_FORMAT,
        "cold recovery snapshot identity or format mismatch"
    );
    Ok(snapshot)
}

/// Whether `snapshot` has all that a server needs to take the source's place.
fn ensure_replayable(
    snapshot: &yinz_types::session_migration::SessionMigrationSnapshot,
) -> Result<()> {
    use yinz_types::session_migration::{MigrationOwnership, MigrationPhase};
    anyhow::ensure!(snapshot.phase!=MigrationPhase::Prepared
        && snapshot.tabs.len()==snapshot.inventory.tabs.len(),
        "source exited before a full terminal snapshot was durable, so its panes cannot be restored. The programs can be taken over from another session: `yinz pty-host list` shows them, and `yinz pty-host adopt ID` takes one. `yinz kill-session` would end them");
    anyhow::ensure!(
        !snapshot.ownership.iter().any(|(_, owner)| matches!(owner, MigrationOwnership::Adopting)),
        "destination exited during an unacknowledged adoption. Some terminal output may be missing, \
         so the saved screen cannot be replayed safely. From another session, run `yinz pty-host list` \
         and `yinz pty-host adopt ID` to take over a program. `yinz kill-session` would end the programs. \
         If all panes were local, run `yinz update --recover --session SESSION` again once the local programs have ended."
    );
    Ok(())
}

fn release_cold_snapshot(store: &Store) -> Result<()> {
    use yinz_types::session_migration::{MigrationOwnership, MigrationPhase};
    let mut snapshot = read_own_snapshot(store)?;
    ensure_replayable(&snapshot)?;
    snapshot.phase = MigrationPhase::Released;
    snapshot.mapping = Default::default();
    snapshot.errors.clear();
    for (_, owner) in &mut snapshot.ownership {
        *owner = MigrationOwnership::Released;
    }
    journal::atomic_snapshot(&store.journal.snapshot, &snapshot)
}

enum TrackingLoss {
    ColdRecovery,
    RetiredSource,
    LegacyReplacement,
}

/// The source acknowledges and replays every hook while it owns the public session name.
/// Once it is dead or has given that name up, hooks reach another server or none, so the
/// snapshot's tracking may predate a transition. The restored source then waits for fresh
/// hooks, like any restart. This includes Codex's transferred input, which would otherwise
/// mark the composer consumed again.
///
/// A replacement without report forwarding can still accept the transferred input.
fn forget_agent_tracking(store: &Store, reason: TrackingLoss) -> Result<()> {
    let (discard_input, context) = match reason {
        TrackingLoss::ColdRecovery => (true, "omit agent tracking from a cold recovery"),
        TrackingLoss::RetiredSource => (true, "omit agent tracking the retired source cannot use"),
        TrackingLoss::LegacyReplacement => {
            (false, "omit agent tracking the replacement cannot use")
        },
    };
    let mut snapshot = read_recovery_snapshot(&store.journal.snapshot).context(context)?;
    for tab in &mut snapshot.tabs {
        for pane in tab
            .payload
            .tiled_panes
            .iter_mut()
            .chain(tab.payload.floating_panes.iter_mut())
        {
            pane.agent_tracking = None;
            if discard_input {
                pane.agent_input = None;
            }
        }
    }
    journal::atomic_snapshot(&store.journal.snapshot, &snapshot).context(context)
}

fn replacement_replays_agent_reports(store: &Store, replacement: &mut Connection) -> Result<bool> {
    let identity = replacement
        .request(&store.journal.operation, Command::Identity)
        .context("ask whether the replacement replays agent reports")?;
    Ok(identity["agent_report_handoff"].as_bool() == Some(true))
}

/// The source has given up the session name, so no new hook reaches it. It seals against
/// connections it already accepted, and the replacement queues the reports it acknowledged
/// ahead of any it receives once it owns the name.
fn forward_agent_reports(
    operation: &str,
    source: &mut Connection,
    replacement: &mut Connection,
) -> Result<()> {
    let reports: Vec<yinz_types::agent::report::AgentReport> = serde_json::from_value(
        source
            .request(operation, Command::TakeAgentReports)
            .context("take the source's agent reports")?,
    )
    .context("decode the source's agent reports")?;
    replacement
        .request(operation, Command::ReplayAgentReports { reports })
        .context("queue the source's agent reports on the replacement")?;
    Ok(())
}

fn query_identity(
    connection: &mut Connection,
    operation: &str,
) -> Result<yinz_types::session_update::ServerIdentity> {
    serde_json::from_value(connection.request(operation, Command::Identity)?)
        .context("decode server process incarnation")
}

fn verify_identity(
    connection: &mut Connection,
    operation: &str,
    expected: &yinz_types::session_update::ServerIdentity,
) -> Result<()> {
    let actual = query_identity(connection, operation)?;
    anyhow::ensure!(
        &actual == expected,
        "session endpoint belongs to a different server incarnation; refusing update recovery"
    );
    Ok(())
}

/// Record the private listener before it can own any terminals or load plugins.
fn record_listener(store: &mut Store, replacement: &mut Connection) -> Result<()> {
    let status = replacement.request(&store.journal.operation, Command::Identity)?;
    let identity =
        serde_json::from_value(status.clone()).context("decode private listener identity")?;
    if let Some(expected) = &store.journal.replacement_identity {
        anyhow::ensure!(
            expected == &identity,
            "private replacement server incarnation changed"
        );
    } else {
        anyhow::ensure!(status.get("initialized").and_then(serde_json::Value::as_bool) == Some(false),
            "private update endpoint already contains an initialized session; refusing to take ownership");
    }
    if let Some(source) = &store.journal.source {
        anyhow::ensure!(
            server_identity(source) != identity,
            "source and replacement refer to the same server"
        );
    }
    store.journal.replacement_incarnation =
        read_incarnation(&identity).or(store.journal.replacement_incarnation.take());
    store.journal.replacement_identity = Some(identity);
    store.save()
}

fn record_replacement(store: &mut Store, replacement: &mut Connection) -> Result<()> {
    record_listener(store, replacement)?;
    let inventory: Inventory =
        serde_json::from_value(replacement.request(&store.journal.operation, Command::Inventory)?)
            .context("inspect initialized replacement server")?;
    anyhow::ensure!(
        inventory.assets.update_target.as_deref() == Some(&store.journal.operation),
        "replacement does not belong to this update operation"
    );
    store.journal.replacement = Some(inventory);
    store.save()
}

/// Where the session's owner listens. The journal is filed under the name the session had when
/// its update started, and it may have been renamed before the transfer.
fn public_socket(journal: &Journal) -> std::path::PathBuf {
    journal.source.as_ref().map_or_else(
        || journal.source_socket.clone(),
        |source| journal.source_socket.with_file_name(&source.session),
    )
}

fn locate_server(store: &Store, replacement: bool) -> Result<Option<Connection>> {
    let server = if replacement {
        replacement_server(store)
    } else {
        source_server(store).ok()
    };
    let Some(server) = server else {
        return Ok(None);
    };
    let expected = &server.identity;
    if let Some((connection, _)) = find_server(store, expected) {
        return Ok(Some(connection));
    }
    if replacement
        || yinz_process::liveness::incarnation_has_exited(
            expected.server_pid,
            server.incarnation.as_ref(),
        )?
    {
        return Ok(None);
    }
    // The source can be renamed until it is paused, and the journal learns its new name only
    // then. The process incarnation still tells it apart from every other session.
    let directory = store
        .journal
        .source_socket
        .parent()
        .context("recorded session socket has no parent")?;
    for entry in std::fs::read_dir(directory).context("look for a renamed source session")? {
        let entry = entry.context("look for a renamed source session")?;
        if !yinz_ipc::consts::is_session_socket_name(&entry.file_name().to_string_lossy()) {
            continue;
        }
        if let Ok(mut connection) = Connection::connect(&entry.path())
            && query_identity(&mut connection, &store.journal.operation)
                .is_ok_and(|identity| &identity == expected)
        {
            return Ok(Some(connection));
        }
    }
    Ok(None)
}

/// A server of this update, at one of the names that its servers can have, and its socket.
fn find_server(
    store: &Store,
    expected: &yinz_types::session_update::ServerIdentity,
) -> Option<(Connection, PathBuf)> {
    let retired = store
        .journal
        .source_socket
        .with_file_name(format!(".retired-{}", store.journal.operation));
    let recovery = store
        .journal
        .source_socket
        .with_file_name(format!(".rollback-{}", store.journal.operation));
    for path in [
        &public_socket(&store.journal),
        &store.journal.source_socket,
        &store.journal.replacement_socket,
        &retired,
        &recovery,
    ] {
        if !path.exists() {
            continue;
        }
        let Ok(mut connection) = Connection::connect(path) else {
            continue;
        };
        match query_identity(&mut connection, &store.journal.operation) {
            Ok(identity) if &identity == expected => return Some((connection, path.clone())),
            // Reading a name is never authority to mutate the unrelated session
            // that may now own it, including after a PID has been reused.
            _ => continue,
        }
    }
    None
}

fn set_installation_state(journal: &mut Journal, index: usize, state: ParticipantState) {
    let installation = journal.participants[index].installation.clone();
    for participant in &mut journal.participants {
        if same_installation(&participant.installation, &installation) {
            participant.state = state;
        }
    }
}

pub(super) fn manual_commit_matches(
    release: &update::Release,
    expected: &Installation,
    attached: &Installation,
    supports_source_update: bool,
) -> Result<bool> {
    if !same_installation(expected, attached) {
        return Ok(false);
    }
    if let Some(source) = &release.source {
        anyhow::ensure!(
            supports_source_update && attached.capabilities.source_update,
            "an attached client of {} cannot attest its source identity; its installation backup is retained",
            attached.executable.display()
        );
        let artifact = source
            .artifacts
            .iter()
            .find(|artifact| artifact.target == attached.target)
            .context("manually attached client has no pinned source artifact")?;
        anyhow::ensure!(
            attached.capabilities.source_binary_sha256.as_deref() == Some(&artifact.binary_sha256),
            "an attached client of {} is not running the pinned source executable; its installation backup is retained",
            attached.executable.display()
        );
        return Ok(true);
    }
    let target = pinned_build_version(release)?;
    anyhow::ensure!(
        update::version(&attached.running_version)? >= target
            && update::version(&attached.installed_version)? >= target,
        "an attached client of {} still runs an older release; its installation backup is retained",
        attached.executable.display()
    );
    Ok(true)
}

pub(super) fn manual_commit_candidates(
    release: &update::Release,
    expected: &Installation,
    clients: &[yinz_types::session_update::Client],
    mut inspect: impl FnMut(ClientId) -> Result<Installation>,
) -> Result<Vec<ClientId>> {
    let mut candidates = Vec::new();
    // Validate every matching attachment before issuing any cleanup request.
    for client in clients.iter().filter(|client| client.supports_update) {
        let identity =
            inspect(client.id).with_context(|| format!("inspect client {}", client.id))?;
        if manual_commit_matches(release, expected, &identity, client.supports_source_update)
            .with_context(|| format!("verify client {}", client.id))?
        {
            candidates.push(client.id);
        }
    }
    Ok(candidates)
}

fn commit_participant(
    paths: &yinz_runtime::RuntimePaths,
    store: &Store,
    index: usize,
    mut source: Option<&mut Connection>,
    replacement: &mut Connection,
) -> Result<serde_json::Value> {
    let participant_record = &store.journal.participants[index];
    let operation = &store.journal.operation;
    let request = ParticipantRequest::Commit {
        operation: operation.clone(),
    };
    match &participant_record.route {
        Route::Server => participate(
            paths,
            ParticipantInvocation {
                executable: participant_record.installation.executable.clone(),
                data_dir: Some(participant_record.installation.data_dir.clone()),
                request,
            },
        ),
        Route::Remote { host, helper, .. } => {
            let configuration: yinz_config::config::Config = decode_configuration(
                paths.config(),
                &store
                    .journal
                    .source
                    .as_ref()
                    .context("missing source configuration")?
                    .configuration,
            )?;
            transport::remote_participant(
                host,
                helper,
                &ParticipantInvocation {
                    executable: participant_record.installation.executable.clone(),
                    data_dir: Some(participant_record.installation.data_dir.clone()),
                    request,
                },
                &configuration.env,
            )
        },
        Route::Client(_) => {
            let originals: Vec<_> = store
                .journal
                .participants
                .iter()
                .filter_map(|candidate| {
                    if same_installation(&candidate.installation, &participant_record.installation)
                        && let Route::Client(id) = candidate.route
                    {
                        return Some(id);
                    }
                    None
                })
                .collect();
            let current: Inventory =
                serde_json::from_value(replacement.request(operation, Command::Inventory)?)
                    .context("locate reconnected installation participant")?;
            let mut errors = Vec::new();
            for client in &current.clients {
                if source.is_some()
                    && client.resumed.as_ref().is_some_and(|(op, original)| {
                        op == operation && originals.contains(original)
                    })
                {
                    match client_participant(replacement, operation, client.id, request.clone()) {
                        Ok(value) => return Ok(value),
                        Err(error) => errors.push(format!("{error:#}")),
                    }
                }
            }
            if source.is_none() {
                ensure_process_dead(&source_server(store)?)?;
                let release: update::Release = serde_json::from_value(
                    store
                        .journal
                        .release
                        .clone()
                        .context("missing selected release")?,
                )
                .context("decode selected release for manual client commitment")?;
                // Manual attachments can service installation cleanup without
                // claiming their original client/configuration was replaced.
                let candidates = manual_commit_candidates(
                    &release,
                    &participant_record.installation,
                    &current.clients,
                    |id| {
                        serde_json::from_value(client_participant(
                            replacement,
                            operation,
                            id,
                            ParticipantRequest::Inventory,
                        )?)
                        .context("inspect manually attached installation")
                    },
                )?;
                for client in candidates {
                    match client_participant(replacement, operation, client, request.clone()) {
                        Ok(value) => return Ok(value),
                        Err(error) => errors.push(format!("{error:#}")),
                    }
                }
            }
            // A client whose re-exec failed can still own its original source
            // connection. Keep this fallback bounded and verify it is attached.
            if let Some(source) = source.as_mut() {
                let current: Inventory =
                    serde_json::from_value(source.request(operation, Command::Inventory)?)
                        .context("locate remaining source participant")?;
                for id in originals {
                    if current.clients.iter().any(|client| client.id == id) {
                        match client_participant(source, operation, id, request.clone()) {
                            Ok(value) => return Ok(value),
                            Err(error) => errors.push(format!("{error:#}")),
                        }
                    }
                }
            }
            bail!(
                "client installation {} is unavailable for commitment; its backup is retained{}",
                participant_record.installation.executable.display(),
                if errors.is_empty() {
                    String::new()
                } else {
                    format!(": {}", errors.join("; "))
                }
            )
        },
    }
}

fn verify_source_readiness(store: &Store, replacement: &mut Connection) -> Result<()> {
    let release: update::Release = serde_json::from_value(
        store
            .journal
            .release
            .clone()
            .context("missing pinned release")?,
    )
    .context("decode pinned source identity")?;
    let Some(source) = release.source else {
        return Ok(());
    };
    let expected = |target: &str| -> Result<&str> {
        Ok(source
            .artifacts
            .iter()
            .find(|artifact| artifact.target == target)
            .context("participant has no pinned source artifact")?
            .binary_sha256
            .as_str())
    };
    let inventory: Inventory =
        serde_json::from_value(replacement.request(&store.journal.operation, Command::Inventory)?)
            .context("verify running source server")?;
    let target = update::target(std::env::consts::OS, std::env::consts::ARCH)?;
    anyhow::ensure!(
        inventory.running_binary_sha256.as_deref() == Some(expected(target)?),
        "replacement server is not running the pinned source executable; backups retained"
    );
    for client in &inventory.clients {
        if !client
            .resumed
            .as_ref()
            .is_some_and(|(operation, _)| operation == &store.journal.operation)
        {
            continue;
        }
        anyhow::ensure!(
            client.supports_source_update,
            "replacement client cannot attest its source identity; backups retained"
        );
        let installed: Installation = serde_json::from_value(client_participant(
            replacement,
            &store.journal.operation,
            client.id,
            ParticipantRequest::Inventory,
        )?)
        .context("verify running source client")?;
        anyhow::ensure!(
            installed.capabilities.source_binary_sha256.as_deref()
                == Some(expected(&installed.target)?),
            "replacement client {} is not running the pinned source executable; backups retained",
            client.id
        );
    }
    Ok(())
}

fn commit(
    paths: &yinz_runtime::RuntimePaths,
    store: &mut Store,
    mut source: Option<&mut Connection>,
    replacement: &mut Connection,
) -> Result<()> {
    anyhow::ensure!(
        store.journal.handoff_committed,
        "cannot commit before the session handoff decision"
    );
    let operation = store.journal.operation.clone();
    verify_identity(
        replacement,
        &operation,
        store
            .journal
            .replacement_identity
            .as_ref()
            .context("replacement incarnation was not recorded")?,
    )?;
    verify_source_readiness(store, replacement)?;
    store.phase(Phase::Commit)?;
    let mut failures = Vec::new();
    for index in unique_participants(&store.journal) {
        if store.journal.participants[index].state == ParticipantState::Committed {
            continue;
        }
        match commit_participant(paths, store, index, source.as_deref_mut(), replacement) {
            Ok(_) => set_installation_state(&mut store.journal, index, ParticipantState::Committed),
            Err(error) => {
                let installation = &store.journal.participants[index].installation;
                failures.push(format!(
                    "{} on {} (data directory {}): {error:#}",
                    installation.executable.display(),
                    installation.host,
                    installation.data_dir.display()
                ));
            },
        }
        store.save()?;
    }
    if !failures.is_empty() {
        let message = format!(
            "the replacement session is active; some installations still require commitment (backups retained): {}",
            failures.join("; ")
        );
        store.journal.errors.extend(failures);
        store.phase(Phase::RecoveryRequired)?;
        bail!("{message}");
    }
    if let Some(source) = source {
        verify_identity(source, &operation, &source_identity(store)?)?;
        source.kill()?;
    }
    cleanup_remote_helpers(paths, store)?;
    cleanup_source_build(store)?;
    store.phase(Phase::Complete)?;
    let release: update::Release =
        serde_json::from_value(store.journal.release.clone().context("missing release")?)
            .context("decode selected release")?;
    replacement.request(&operation, Command::Notify { text: format!(
        "Updated to {}. Replaced {} clients; {} disconnected; {} legacy clients need a manual update/restart on their host.",
        release.tag_name, store.journal.restarted_clients.len(), store.journal.disconnected_clients.len(), store.journal.restart_required.len(),
    ) }).context("show completed update status")?;
    Ok(())
}

fn cleanup_source_build(store: &Store) -> Result<()> {
    if store.journal.source_build {
        for path in [
            store.directory.join("source").join("checkout"),
            store.directory.join("source-artifacts"),
        ] {
            match std::fs::remove_dir_all(&path) {
                Ok(()) => {},
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {},
                Err(error) => return Err(error).context("clean committed source build artifacts"),
            }
        }
    }
    Ok(())
}

fn notify_plugin_repair(
    replacement: &mut Connection,
    operation: &str,
    readiness: &Result<serde_json::Value>,
) {
    if let Err(error) = readiness {
        replacement.request(operation, Command::Notify {
            text: format!("The updated session is active; installation backups are retained. Grant requested plugin permissions or reload the failed plugin, then invoke Update Yinz again to finish. Plugin readiness: {error:#}"),
        }).context("notify active replacement about plugin repair").non_fatal();
    }
}

/// Once the replacement has exited and the source is retired or exited,
/// there is no live migration to finish.
/// Honor the durable handoff decision and release installation claims without
/// replaying a stale terminal snapshot into a newer session.
fn finish_retired(
    paths: &yinz_runtime::RuntimePaths,
    store: &mut Store,
    mut source: Option<&mut Connection>,
) -> Result<()> {
    anyhow::ensure!(
        store.journal.handoff_committed,
        "session handoff is not committed"
    );
    if let Some(source) = source.as_deref_mut() {
        verify_identity(source, &store.journal.operation, &source_identity(store)?)?;
        let inventory: Inventory =
            serde_json::from_value(source.request(&store.journal.operation, Command::Inventory)?)
                .context("inspect retired source session")?;
        anyhow::ensure!(
            inventory.session == format!(".retired-{}", store.journal.operation),
            "source session is not retired; retain installation backups"
        );
    } else {
        ensure_process_dead(&source_server(store)?)?;
    }
    ensure_process_dead(&replacement_server(store).context("missing replacement incarnation")?)?;
    commit_without_replacement(paths, store)?;
    cleanup_remote_helpers(paths, store)?;
    if let Some(source) = source {
        source.kill()?;
    }
    cleanup_source_build(store)?;
    store.phase(Phase::Complete)
}

/// The handoff is decided, so an installation that cannot be asked keeps its release until its next
/// update or its user commits it. Only an installation on this host must be committed now.
fn commit_without_replacement(paths: &yinz_runtime::RuntimePaths, store: &mut Store) -> Result<()> {
    let server_host = store.journal.server_host().map(str::to_owned);
    while let Some(index) = unique_participants(&store.journal)
        .into_iter()
        .find(|index| store.journal.participants[*index].state != ParticipantState::Committed)
    {
        let participant = &store.journal.participants[index];
        let invocation = ParticipantInvocation {
            executable: participant.installation.executable.clone(),
            data_dir: Some(participant.installation.data_dir.clone()),
            request: ParticipantRequest::Commit {
                operation: store.journal.operation.clone(),
            },
        };
        let committed = match &participant.route {
            Route::Remote { host, helper, .. } => store
                .journal
                .source
                .as_ref()
                .context("missing source configuration")
                .and_then(|source| decode_configuration(paths.config(), &source.configuration))
                .and_then(|config| {
                    transport::remote_participant(host, helper, &invocation, &config.env)
                }),
            Route::Client(_)
                if server_host.as_deref() != Some(participant.installation.host.as_str()) =>
            {
                Err(anyhow!("its client is disconnected"))
            },
            Route::Client(_) | Route::Server => {
                participate(paths, invocation)?;
                Ok(serde_json::Value::Null)
            },
        };
        match committed {
            Ok(_) => set_installation_state(&mut store.journal, index, ParticipantState::Committed),
            Err(error) => commit_later(&mut store.journal, index, &error),
        }
        store.save()?;
    }
    Ok(())
}

fn commit_later(journal: &mut Journal, index: usize, error: &anyhow::Error) {
    let participant = journal.participants[index].clone();
    journal
        .participants
        .retain(|other| !same_installation(&other.installation, &participant.installation));
    journal.errors.push(format!(
        "The installation {} on {} has the release of this update, but still has to accept it, \
         which its next update does: {error:#}",
        participant.installation.executable.display(),
        participant.place(),
    ));
    journal.commit_pending.push(participant);
}

fn finish_forward(
    paths: &yinz_runtime::RuntimePaths,
    store: &mut Store,
    mut source: Option<&mut Connection>,
    replacement: Option<&mut Connection>,
) -> Result<()> {
    let mut found = if replacement.is_none() {
        locate_server(store, true)?
    } else {
        None
    };
    let Some(replacement) = replacement.or(found.as_mut()) else {
        return finish_retired(paths, store, source);
    };
    let operation = store.journal.operation.clone();
    verify_identity(
        replacement,
        &operation,
        store
            .journal
            .replacement_identity
            .as_ref()
            .context("missing replacement incarnation")?,
    )?;
    let inventory: Inventory =
        serde_json::from_value(replacement.request(&operation, Command::Inventory)?)
            .context("inspect committed replacement session")?;
    let original = store
        .journal
        .source
        .as_ref()
        .context("missing original session identity")?
        .clone();
    anyhow::ensure!(
        inventory.session == original.session
            && inventory.assets.update_target.as_deref() == Some(&operation),
        "replacement no longer owns the committed logical session"
    );
    // The decision was persisted before FinishMigration. Replaying it is safe
    // both before and after its original acknowledgement was lost.
    let plugins = replacement.request(&operation, Command::FinishMigration)
        .context("migrated plugins require repair; the destination remains active and installation backups are retained");
    let clients = (|| -> Result<()> {
        if let Some(source) = source.as_deref_mut() {
            reconnect_clients(store, source, replacement)?;
        } else {
            ensure_process_dead(&source_server(store)?)
                .context("source attachment ownership remains uncertain")?;
            let ready: Vec<_> = inventory
                .clients
                .iter()
                .filter_map(|client| {
                    client
                        .resumed
                        .as_ref()
                        .filter(|(op, _)| op == &operation)
                        .map(|(_, id)| *id)
                })
                .collect();
            for id in ready {
                if !store.journal.restarted_clients.contains(&id) {
                    store.journal.restarted_clients.push(id);
                }
                store
                    .journal
                    .restart_required
                    .retain(|pending| *pending != id);
            }
            for client in &original.clients {
                if !store.journal.restart_attempted.contains(&client.id)
                    && !store.journal.restarted_clients.contains(&client.id)
                {
                    // Proven source death disconnected attachments which were
                    // never asked to exec. Attempted restarts remain ambiguous.
                    if !store.journal.disconnected_clients.contains(&client.id) {
                        store.journal.disconnected_clients.push(client.id);
                    }
                    store.journal.restart_required.retain(|id| *id != client.id);
                }
            }
            store.save()?;
            let missing: Vec<_> = original
                .clients
                .iter()
                .filter(|client| {
                    client.supports_update
                        && !store.journal.restarted_clients.contains(&client.id)
                        && (store.journal.restart_attempted.contains(&client.id)
                            || !store.journal.disconnected_clients.contains(&client.id))
                })
                .map(|client| client.id)
                .collect();
            anyhow::ensure!(missing.is_empty(), "source server exited before {} clients acknowledged restart (original IDs: {:?}); replacement is active and backups are retained; recover a reconnected client with `yinz update --resume-client ORIGINAL_ID --client CURRENT_ID --session SESSION` on the server host with its original --data-dir", missing.len(), missing.iter().map(|id| id.get()).collect::<Vec<_>>());
        }
        Ok(())
    })();
    notify_plugin_repair(replacement, &operation, &plugins);
    plugins?;
    clients?;
    commit(paths, store, source, replacement)
}

/// Take back every terminal that the replacement may own. It answers only once it owns none.
fn release_destination(store: &Store, destination: &mut Connection, original: &str) -> Result<()> {
    let operation = &store.journal.operation;
    verify_identity(
        destination,
        operation,
        store
            .journal
            .replacement_identity
            .as_ref()
            .context("missing replacement incarnation")?,
    )?;
    // Identity also reports initialization without waiting for session
    // startup, so a failed release cannot deadlock on an empty listener.
    let status = destination.request(operation, Command::Identity)?;
    if status
        .get("initialized")
        .and_then(serde_json::Value::as_bool)
        != Some(true)
    {
        return Ok(());
    }
    anyhow::ensure!(
        status
            .get("update_operation")
            .and_then(serde_json::Value::as_str)
            == Some(operation),
        "replacement initialization belongs to another update"
    );
    let current: Inventory =
        serde_json::from_value(destination.request(operation, Command::Inventory)?)
            .context("inspect recovery destination endpoint")?;
    let public_owner = Connection::connect(&public_socket(&store.journal))
        .ok()
        .and_then(|mut connection| query_identity(&mut connection, operation).ok());
    if current.session == original
        && public_owner.as_ref() == store.journal.replacement_identity.as_ref()
    {
        // Release the public endpoint while migration's authority is
        // still active; AbortMigration retires that authority.
        destination.rename(operation, &replacement_name(operation))?;
    }
    destination
        .request(operation, Command::AbortMigration)
        .context("release destination-owned terminals before restoring source")?;
    Ok(())
}

/// [`ensure_process_dead`] for a server whose connection was just lost: it closes its connections
/// a moment before its process is gone.
fn await_process_death(server: &RecordedServer) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let dead = ensure_process_dead(server);
        if dead.is_ok() || Instant::now() >= deadline {
            return dead;
        }
        std::thread::park_timeout(Duration::from_millis(20));
    }
}

fn recover(
    paths: &yinz_runtime::RuntimePaths,
    store: &mut Store,
    source: &mut Connection,
    replacement: Option<&mut Connection>,
) -> Result<()> {
    if store.journal.handoff_committed {
        return finish_forward(paths, store, Some(source), replacement);
    }
    verify_identity(source, &store.journal.operation, &source_identity(store)?)?;
    store.phase(Phase::Recovering)?;
    let operation = store.journal.operation.clone();
    let result = (|| {
        let original = store
            .journal
            .source
            .as_ref()
            .context("missing original session")?
            .session
            .clone();
        let mut replacement = replacement;
        let mut lost = false;
        if let Some(destination) = replacement.as_deref_mut()
            && let Err(error) = release_destination(store, destination, &original)
        {
            // The replacement may have died under this connection, or only the connection broke.
            // The recorded process decides which, not the error.
            log::warn!("reconnect to the replacement of update {operation}: {error:#}");
            replacement = None;
            lost = true;
        }
        let mut found = None;
        if replacement.is_none() {
            found = locate_server(store, true)?;
            if let Some(destination) = found.as_mut() {
                release_destination(store, destination, &original)?;
            } else if let Some(server) = replacement_server(store) {
                if lost {
                    await_process_death(&server)
                } else {
                    ensure_process_dead(&server)
                }
                .context("replacement ownership is uncertain")?;
                if store.journal.snapshot.exists() && !store.journal.source_restored {
                    release_cold_snapshot(store)?;
                }
            } else {
                anyhow::ensure!(store.journal.replacement.is_none(), "replacement ownership is uncertain; cannot restore source until it is inspected");
            }
        }
        let replacement = replacement.or(found.as_mut());
        // The source process is the old generation. Restore its builtin sources
        // before Adopt queues any plugin initialization, and before Finish lets
        // those plugins write persisted state again.
        let mut failures = Vec::new();
        for index in unique_participants(&store.journal).into_iter().rev() {
            if store.journal.participants[index].state.rollback_complete() {
                continue;
            }
            match rollback_participant(paths, source, store, index) {
                Ok(_) => {
                    set_installation_state(&mut store.journal, index, ParticipantState::RolledBack)
                },
                Err(error) if leave_behind(&mut store.journal, index, &error) => {},
                Err(error) => failures.push(format!(
                    "Installation {} recovery: {error:#}",
                    store.journal.participants[index]
                        .installation
                        .executable
                        .display()
                )),
            }
            store.save()?;
        }
        // Reopen the public source once its own code and builtin pair is old
        // again. Disconnected client-only installations keep their backups, but
        // must be able to reconnect before their rollback can be serviced.
        anyhow::ensure!(
            store
                .journal
                .participants
                .iter()
                .filter(|participant| matches!(participant.route, Route::Server))
                .all(|participant| participant.state.rollback_complete()),
            "source installation still requires recovery: {}",
            failures.join("; ")
        );
        let snapshot = if store.journal.snapshot.exists() {
            Some(read_recovery_snapshot(&store.journal.snapshot)?)
        } else {
            None
        };
        let released = snapshot.as_ref().is_some_and(|snapshot| {
            snapshot.phase != yinz_types::session_migration::MigrationPhase::Prepared
        });
        if released && !store.journal.source_restored {
            let current: Inventory =
                serde_json::from_value(source.request(&operation, Command::Inventory)?)
                    .context("inspect source endpoint before restoration")?;
            if current.session != original {
                forget_agent_tracking(store, TrackingLoss::RetiredSource)?;
            }
            source.request(
                &operation,
                Command::AdoptMigration {
                    snapshot: store.journal.snapshot.clone(),
                },
            )?;
        }
        let current: Inventory =
            serde_json::from_value(source.request(&operation, Command::Inventory)?)
                .context("inspect source recovery endpoint")?;
        let public_owner = Connection::connect(&public_socket(&store.journal))
            .ok()
            .and_then(|mut connection| query_identity(&mut connection, &operation).ok());
        // A source that never released its terminals never gave its name up either. A different
        // one is the user's, and it stays.
        if released
            && (current.session != original
                || public_owner.as_ref() != Some(&source_identity(store)?))
        {
            source.rename(&operation, &original)?;
        }
        store.journal.source_restored = true;
        store.save()?;
        if released {
            source.request(&operation, Command::FinishMigration)?;
        } else {
            source.request(&operation, Command::AbortMigration)?;
        }
        if let Some(destination) = replacement {
            // It has given everything back, so it only has to be gone.
            let server = replacement_server(store).context("missing replacement incarnation")?;
            if let Err(error) = ending::stop_server(destination, &operation, &server) {
                await_process_death(&server).context(error)?;
            }
            ending::forget_private_name(
                paths,
                &store.journal,
                &replacement_name(&operation),
                ending::Layout::Discard,
            );
        }
        anyhow::ensure!(
            failures.is_empty(),
            "source session is restored; some update participants still require recovery: {}",
            failures.join("; ")
        );
        cleanup_remote_helpers(paths, store)?;
        store.phase(Phase::Failed)?;
        Ok(())
    })();
    if let Err(error) = &result {
        store
            .journal
            .errors
            .push(format!("Recovery incomplete: {error:#}"));
        store.phase(Phase::RecoveryRequired)?;
    }
    result
}

fn read_recovery_snapshot(
    path: &Path,
) -> Result<yinz_types::session_migration::SessionMigrationSnapshot> {
    serde_json::from_reader(std::io::BufReader::new(
        std::fs::File::open(path).context("open recovery snapshot")?,
    ))
    .context("read recovery snapshot")
}

#[cfg(test)]
#[path = "../unit/live_update_cold_recovery.rs"]
mod cold_recovery_tests;

#[cfg(all(
    test,
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
#[path = "../unit/source_build_coordinator.rs"]
mod source_build_tests;

#[cfg(test)]
#[path = "../unit/prerelease_coordinator.rs"]
mod prerelease_tests;

#[cfg(test)]
#[path = "../unit/live_update_discovery.rs"]
mod discovery_tests;

#[cfg(test)]
#[path = "../unit/update_preparation.rs"]
mod preparation_tests;
