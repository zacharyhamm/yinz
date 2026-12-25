//! The plugin thread owns admission, queue order and publication. Workers
//! return owned selections, never a reference into the live generation.
use super::*;
use crate::{manifest_build, runner::Runner};
use std::sync::mpsc::{self, Receiver};
use yinz_plugin_authoring::{git, LogIdentity};

pub(super) enum Purpose {
    Initial(Box<LoadingContext>),
    Reload(Option<crate::TerminalId>),
    Attach(ClientId),
}

pub(super) struct Selection {
    pub config: PluginConfig,
    pub registry: Arc<crate::runner_registry::RunnerRegistry>,
    pub runner: Result<Arc<dyn Runner>>,
    pub marker: Option<String>,
    pub reservation: Option<Reservation>,
}

/// Moved into the executor closure. Rejection and early returns release too.
pub(super) struct Reservation(u64, ThreadSenders);
impl Drop for Reservation {
    fn drop(&mut self) {
        let _ = self
            .1
            .send_to_plugin(PluginInstruction::ManifestReleased(self.0));
    }
}

struct Attempt {
    id: PluginId,
    purpose: Purpose,
    load: Option<u64>,
    generations: Vec<u64>,
    registry: Arc<crate::runner_registry::RunnerRegistry>,
    token: Arc<AtomicBool>,
    cancel: Arc<AtomicBool>,
}

enum Phase {
    Resolving(Receiver<Result<git::InstalledPlugin>>, Box<PluginConfig>),
    Waiting(Box<Selection>),
    Building(Receiver<Selection>),
}

struct Pending {
    attempt: Attempt,
    path: Option<PathBuf>,
    phase: Phase,
}

struct Handoff {
    id: PluginId,
    path: PathBuf,
}

#[derive(Default)]
pub(in crate::plugin_bridge) struct Builds {
    next: u64,
    pending: BTreeMap<u64, Pending>,
    handoffs: HashMap<u64, Handoff>,
    // A Git replacement without a build has no reservation to hold joins
    // through cleanup. Wait for its load-scoped failure or replay instead.
    replacing: HashSet<PluginId>,
    deferred: HashMap<PluginId, Vec<ClientId>>,
    pub(in crate::plugin_bridge) errors: HashMap<PluginId, String>,
    pub(in crate::plugin_bridge) attach_errors: HashSet<PluginId>,
    pub(in crate::plugin_bridge) reload_paths: HashMap<PluginId, RunPlugin>,
}

impl Builds {
    pub(in crate::plugin_bridge) fn reload_build_pending(&self, id: PluginId) -> bool {
        self.pending.values().any(|p| {
            p.attempt.id == id
                && matches!(p.attempt.purpose, Purpose::Reload(_))
                && p.path.is_some()
        })
    }

    fn build_in_progress(&self, id: PluginId) -> bool {
        self.handoffs.values().any(|handoff| handoff.id == id)
            || self
                .pending
                .values()
                .any(|p| p.attempt.id == id && !matches!(p.phase, Phase::Resolving(..)))
    }

    fn busy(&self, id: PluginId) -> bool {
        self.replacing.contains(&id)
            || self.pending.values().any(|p| p.attempt.id == id)
            || self.handoffs.values().any(|handoff| handoff.id == id)
    }

    pub(super) fn begin_replacement(&mut self, id: PluginId, selection: &Selection) {
        if selection.reservation.is_none()
            && matches!(selection.config.location, RunPluginLocation::Git(_))
        {
            self.replacing.insert(id);
        } else {
            self.replacing.remove(&id);
        }
    }

    pub(super) fn clear_error(&mut self, id: PluginId) {
        self.errors.remove(&id);
        self.attach_errors.remove(&id);
    }

    pub(super) fn fail_load(&mut self, id: PluginId) {
        self.clear_error(id);
        self.replacing.remove(&id);
        self.deferred.remove(&id);
    }

    pub(super) fn cancel(&mut self, id: PluginId) {
        self.fail_load(id);
        self.pending
            .retain(|_, p| p.attempt.id != id || !matches!(p.phase, Phase::Waiting(_)));
        for p in self.pending.values().filter(|p| p.attempt.id == id) {
            p.attempt.cancel.store(true, Ordering::Release);
        }
    }

    pub(super) fn disconnect(&mut self, client: ClientId) -> Vec<PluginId> {
        let mut released = Vec::new();
        for clients in self.deferred.values_mut() {
            clients.retain(|c| *c != client);
        }
        self.pending.retain(|_, p| {
            if matches!(p.attempt.purpose, Purpose::Attach(c) if c == client) {
                p.attempt.cancel.store(true, Ordering::Release);
                if matches!(p.phase, Phase::Waiting(_)) {
                    released.push(p.attempt.id);
                    return false;
                }
            }
            true
        });
        released
    }

    pub(super) fn wait(&mut self, deadline: Instant) {
        for (_, p) in std::mem::take(&mut self.pending) {
            let left = deadline.saturating_duration_since(Instant::now());
            match p.phase {
                Phase::Building(rx) => {
                    let _ = rx.recv_timeout(left);
                },
                Phase::Resolving(rx, _) => {
                    let _ = rx.recv_timeout(left);
                },
                _ => {},
            }
        }
    }
}

fn background<T: Send + 'static>(
    senders: ThreadSenders,
    ticket: u64,
    tx: mpsc::Sender<T>,
    work: impl FnOnce() -> T + Send + 'static,
) {
    yinz_bus::global_async_runtime::get_tokio_runtime().spawn_blocking(move || {
        let _ = tx.send(work());
        let _ = senders.send_to_plugin(PluginInstruction::ManifestPrepared(ticket));
    });
}

/// Runs `work`, and turns a panic into an error. A worker that ended without a result would
/// leave its load pending for good, and every session update waits for the loads.
fn catch_panic<T>(work: impl FnOnce() -> Result<T>) -> Result<T> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(work)).unwrap_or_else(|payload| {
        let reason = payload
            .downcast_ref::<&str>()
            .copied()
            .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
            .unwrap_or("no reason given");
        Err(anyhow!("plugin preparation panicked: {reason}"))
    })
}

impl PluginBridge {
    fn show_attachment_build(&mut self, id: PluginId, client: ClientId, failure: Option<&str>) {
        if self.panes.lock().unwrap().surface(id) != Some(Surface::Pane) {
            return;
        }
        let mut indication = LoadingIndication::building(format!("plugin_{id}"));
        if let Some(reason) = failure {
            indication.indicate_loading_error(format!(
                "{reason}\nRetry with yinz plugins reload plugin_{id}"
            ));
        } else if let Some(cache) = self.attaching.get_mut(&(id, client)) {
            cache.showing_build = true;
        }
        self.senders
            .send_to_screen(ScreenInstruction::StartClientPluginLoadingIndication(
                id, client, indication,
            ))
            .context("show attachment build status")
            .non_fatal();
    }

    fn track_attachment(&mut self, id: PluginId, client: ClientId) {
        self.attaching.entry((id, client)).or_insert_with(|| {
            self.next_load_id += 1;
            AttachmentCache {
                showing_build: false,
                ticket: self.next_load_id,
                global_prefix: self
                    .cached_events_for_pending_plugins
                    .get(&id)
                    .map_or(0, Vec::len),
                messages: Vec::new(),
            }
        });
    }

    pub(super) fn defer_attachment(&mut self, id: PluginId, client: ClientId) -> bool {
        if !self.builds.busy(id) {
            return false;
        }
        // The executor may already have taken its peer snapshot. Keep the
        // same ticket until replay can see which clients actually started.
        self.track_attachment(id, client);
        if self.builds.build_in_progress(id) {
            self.show_attachment_build(id, client, None);
        }
        self.builds.deferred.entry(id).or_default().push(client);
        true
    }

    /// The screen has recorded `plugins` as loading. Tell it which of them are not, and what it
    /// can have missed about those: whether they run headless.
    ///
    /// A load that begins after this answer is reported after it, so it cannot be taken for one
    /// of these.
    pub(crate) fn check_loads(&self, mut plugins: Vec<PluginId>) {
        plugins.retain(|id| !self.load_in_progress(*id));
        if plugins.is_empty() {
            return;
        }
        log::info!(
            "session update: the screen has {} recorded as loading, but no such load is in progress",
            plugins
                .iter()
                .map(|id| format!("plugin_{id}"))
                .collect::<Vec<_>>()
                .join(", ")
        );
        for id in &plugins {
            let failed = self.latest_plugin_errors.contains_key(id)
                && !self.plugin_map.lock().unwrap().has_available_instance(*id);
            let effects = self.panes.lock().unwrap().restate_headless(*id, failed);
            send_effects(&self.senders, effects);
        }
        self.senders
            .send_to_screen(ScreenInstruction::PluginLoadsEnded(plugins))
            .context("report plugin loads that ended")
            .non_fatal();
    }

    /// Whether a load, a reload or a client's attachment of the plugin is still to end.
    fn load_in_progress(&self, id: PluginId) -> bool {
        self.loading_plugins
            .iter()
            .any(|(loading, _)| *loading == id)
            || self.builds.busy(id)
            || self.attaching.keys().any(|(attaching, _)| *attaching == id)
    }

    pub(crate) fn cancel_builds(&self) {
        for p in self.builds.pending.values() {
            p.attempt.cancel.store(true, Ordering::Release);
        }
    }

    pub(in crate::plugin_bridge) fn check_build(&self, id: PluginId) -> Result<()> {
        if self.builds.build_in_progress(id) {
            bail!("plugin_{id} build already in progress");
        }
        Ok(())
    }

    /// A reload by ID can be building B while the map still publishes A.
    /// Refuse a matching URL reload before it can fall back to starting B.
    pub(in crate::plugin_bridge) fn check_build_target(
        &self,
        run: &RunPlugin,
        configuration: Option<&BTreeMap<String, String>>,
    ) -> Result<()> {
        if self.builds.pending.is_empty() && self.builds.handoffs.is_empty() {
            return Ok(());
        }
        let Ok(config) = self.select_plugin(run) else {
            return Ok(());
        };
        let Some(candidate) = config.local_manifest() else {
            return Ok(());
        };
        let building = self
            .builds
            .pending
            .values()
            .filter_map(|p| Some((p.attempt.id, p.path.as_ref()?)));
        for (id, root) in building.chain(
            self.builds
                .handoffs
                .values()
                .map(|handoff| (handoff.id, &handoff.path)),
        ) {
            if *root == candidate.root
                && let Some(live) = self.run_plugin_of_plugin_id(id)
                && configuration
                    .is_none_or(|wanted| *wanted == live.configuration.without_caller_context())
            {
                self.check_build(id)?;
            }
        }
        Ok(())
    }

    pub(super) fn prepare_manifest(
        &mut self,
        id: PluginId,
        mut config: PluginConfig,
        purpose: Purpose,
    ) -> Result<()> {
        if matches!(purpose, Purpose::Reload(_)) {
            // Direct ID reloads can supersede repository selection before
            // admission. No supersession is allowed once a build is queued.
            for pending in self.builds.pending.values().filter(|p| p.attempt.id == id) {
                pending.attempt.cancel.store(true, Ordering::Release);
            }
        }
        let attempt = Attempt {
            id,
            registry: self.registry.clone(),
            generations: if matches!(purpose, Purpose::Initial(_)) {
                Vec::new()
            } else {
                self.plugin_map.lock().unwrap().active_generations(id)
            },
            purpose,
            load: self.load_ids.get(&id).copied(),
            token: self.cancel_tokens.get(&id).cloned().unwrap_or_default(),
            cancel: Arc::default(),
        };
        if let RunPluginLocation::Git(source) = config.location.clone()
            && config.repository_root.is_none()
        {
            self.builds.next += 1;
            let ticket = self.builds.next;
            self.acknowledge(&attempt);
            let entries = self
                .plugin_aliases
                .lock()
                .unwrap()
                .aliases
                .values()
                .filter_map(|plugin| match &plugin.location {
                    RunPluginLocation::Git(other)
                        if other.repo == source.repo && other.revision == source.revision =>
                    {
                        Some(other.clone())
                    },
                    _ => None,
                })
                .collect::<Vec<_>>();
            let data = self.yinz_data_dir.clone();
            let cancel = attempt.cancel.clone();
            let (tx, rx) = mpsc::channel();
            background(self.senders.clone(), ticket, tx, move || {
                catch_panic(|| git::resolve(&data, &source, &entries, &cancel))
                    .context(LogIdentity::repository(&source).marker())
            });
            self.builds.pending.insert(
                ticket,
                Pending {
                    attempt,
                    path: None,
                    phase: Phase::Resolving(rx, Box::new(config)),
                },
            );
            return Ok(());
        }
        let result = if matches!(attempt.purpose, Purpose::Reload(_)) {
            config.reselect_manifest(
                [
                    self.user_plugin_dir.as_deref(),
                    self.site_plugin_dir.as_deref(),
                ]
                .into_iter()
                .flatten(),
            )
        } else {
            Ok(())
        };
        self.select_runner(attempt, config, result)
    }

    fn acknowledge(&self, attempt: &Attempt) {
        if let Purpose::Initial(_) = attempt.purpose
            && let Some(load) = attempt.load
        {
            let mut panes = self.panes.lock().unwrap();
            send_effects(&self.senders, panes.resolving(attempt.id, load));
        }
    }

    fn log_reload_build(&self, id: PluginId, ticket: u64, progress: &str) {
        if let Some(marker) = self.plugin_map.lock().unwrap().log_identity(id) {
            log::info!("{marker} plugin_{id} reload build #{ticket} {progress}");
        }
    }

    fn select_runner(
        &mut self,
        attempt: Attempt,
        mut config: PluginConfig,
        result: Result<()>,
    ) -> Result<()> {
        let marker = std::sync::OnceLock::new();
        let runner = result.and_then(|()| attempt.registry.select(&mut config, Some(&marker)));
        let mut selection = Selection {
            registry: attempt.registry.clone(),
            config,
            runner,
            marker: marker.into_inner(),
            reservation: None,
        };
        if let Err(error) = &selection.runner
            && let Some(file) =
                error.downcast_ref::<yinz_config::plugin_manifest::ManifestFileError>()
            && file.is_build_program()
        {
            let entry = error.downcast_ref::<git::ManifestEntry>();
            let requested = match (&selection.config.location, entry) {
                (RunPluginLocation::Git(source), Some(entry)) => source == &entry.0,
                (_, None) => true,
                _ => false,
            };
            if requested {
                selection.marker.get_or_insert_with(|| {
                    LogIdentity::manifest(&selection.config.location, &file.selected).marker()
                });
                if matches!(attempt.purpose, Purpose::Reload(_)) {
                    self.builds.next += 1;
                    self.log_reload_build(
                        attempt.id,
                        self.builds.next,
                        "failed before starting the build program. See latest_error in yinz plugins list --running --json",
                    );
                }
                return self.publish(attempt, selection, true);
            }
        }
        if selection
            .runner
            .as_ref()
            .ok()
            .and_then(|r| r.build())
            .is_none()
        {
            return self.publish(attempt, selection, false);
        }
        if !matches!(selection.config.location, RunPluginLocation::Git(_)) {
            self.acknowledge(&attempt);
        }
        let Some(path) = selection
            .config
            .manifest
            .as_ref()
            .map(|manifest| manifest.root.clone())
        else {
            // Published, so that the load ends and is reported.
            selection.runner = Err(anyhow!("missing build selection"));
            return self.publish(attempt, selection, false);
        };
        // Git may have answered the launch long before build admission.
        if let Purpose::Initial(_) = attempt.purpose
            && let Some(load) = attempt.load
            && let Some(client) = self.panes.lock().unwrap().build_client(attempt.id, load)
        {
            self.senders
                .send_to_screen(ScreenInstruction::PluginBuildQueued(attempt.id, client))
                .context("show queued plugin build")
                .non_fatal();
        }
        // Order by admission, not Git request time. A late resolution must
        // never sort ahead of an already running build or reuse its notification.
        self.builds.next += 1;
        let ticket = self.builds.next;
        if let Purpose::Attach(client) = attempt.purpose {
            self.track_attachment(attempt.id, client);
            self.show_attachment_build(attempt.id, client, None);
        } else if matches!(attempt.purpose, Purpose::Reload(_)) {
            self.log_reload_build(attempt.id, ticket, "queued");
            // Git selection can defer joins before we know there's a build.
            // A prior handoff may already have replayed some of these clients.
            if let Some(clients) = self.builds.deferred.get(&attempt.id).cloned() {
                for client in clients {
                    if self.attaching.contains_key(&(attempt.id, client)) {
                        self.show_attachment_build(attempt.id, client, None);
                    }
                }
            }
        }
        self.builds.pending.insert(
            ticket,
            Pending {
                attempt,
                path: Some(path.clone()),
                phase: Phase::Waiting(Box::new(selection)),
            },
        );
        self.start_next(&path);
        Ok(())
    }

    fn start_next(&mut self, path: &std::path::Path) {
        if self
            .builds
            .handoffs
            .values()
            .any(|handoff| handoff.path == path)
        {
            return;
        }
        let Some((&ticket, pending)) = self
            .builds
            .pending
            .iter_mut()
            .find(|(_, p)| p.path.as_deref() == Some(path))
        else {
            return;
        };
        if !matches!(pending.phase, Phase::Waiting(_)) {
            return;
        }
        let (tx, rx) = mpsc::channel();
        let Phase::Waiting(selection) = std::mem::replace(&mut pending.phase, Phase::Building(rx))
        else {
            unreachable!()
        };
        let mut selection = *selection;
        let cancel = pending.attempt.cancel.clone();
        let root = path.to_owned();
        let data = self.yinz_data_dir.clone();
        let load_cancel = pending.attempt.token.clone();
        background(self.senders.clone(), ticket, tx, move || {
            selection.runner = selection.runner.and_then(|runner| {
                catch_panic(|| {
                    let search = (selection.registry.1)()
                        .find_map(|(key, value)| (key == "PATH").then_some(value));
                    manifest_build::run(
                        &root,
                        runner.build().context("missing build command")?,
                        selection
                            .marker
                            .as_deref()
                            .context("missing manifest identity")?,
                        search.as_deref(),
                        || cancel.load(Ordering::Acquire) || load_cancel.load(Ordering::Acquire),
                        manifest_build::TIMEOUT,
                    )?;
                    let entry = runner.read_entry(&selection.config, [None, None], &data)?;
                    let prepared = runner.prepare(entry, true)?;
                    runner
                        .spec(&prepared, &selection.registry)
                        .context("validate build output")?;
                    Ok(())
                })?;
                Ok(runner)
            });
            selection
        });
    }

    pub(crate) fn manifest_prepared(&mut self, ticket: u64) -> Result<()> {
        let Some(pending) = self.builds.pending.remove(&ticket) else {
            return Ok(());
        };
        let a = &pending.attempt;
        let id = a.id;
        let current = {
            let map = self.plugin_map.lock().unwrap();
            // All old owners can leave during preparation. A newly attached
            // client must still be allowed to start its own first instance.
            map.load_is_current(id, &a.token)
                && (a.generations.is_empty()
                    || !map.has_available_instance(id)
                    || a.generations
                        .iter()
                        .any(|g| map.contains_generation(id, *g)))
        };
        if a.cancel.load(Ordering::Acquire) || self.load_ids.get(&id).copied() != a.load || !current
        {
            if let Purpose::Attach(client) = a.purpose {
                self.discard_attachment(id, client, "Attachment cancelled before pipe delivery");
            }
            self.advance(id, pending.path);
            return Ok(());
        }
        match pending.phase {
            Phase::Resolving(rx, mut config) => {
                // A selection that cannot be read fails the load like one that failed, or the
                // plugin would stay in `loading_plugins` with nothing left to end its load.
                let result = rx
                    .try_recv()
                    .context("receive Git selection")
                    .and_then(|installed| installed)
                    .map(|installed| {
                        config.path = installed.entrypoint;
                        config.repository_root = Some(installed.root);
                        config.installed_commit = installed.commit;
                    });
                let result = self.select_runner(pending.attempt, *config, result);
                self.advance(id, None);
                result
            },
            Phase::Building(rx) => {
                let mut selection = rx.try_recv().context("receive build result")?;
                if matches!(pending.attempt.purpose, Purpose::Reload(_)) {
                    let outcome = if selection.runner.is_ok() {
                        "succeeded, starting replacement"
                    } else {
                        "failed, see latest_error for the attempted source"
                    };
                    self.log_reload_build(id, ticket, outcome);
                }
                selection.reservation = Some(Reservation(ticket, self.senders.clone()));
                self.builds.handoffs.insert(
                    ticket,
                    Handoff {
                        id,
                        path: pending.path.context("missing build root")?,
                    },
                );
                self.publish(pending.attempt, selection, true)
            },
            Phase::Waiting(_) => {
                self.builds.pending.insert(ticket, pending);
                Ok(())
            },
        }
    }

    pub(crate) fn manifest_released(&mut self, ticket: u64) {
        if let Some(Handoff { id, path, .. }) = self.builds.handoffs.remove(&ticket) {
            if self.run_plugin_of_loading_plugin_id(id).is_none() {
                let run = self.builds.reload_paths.remove(&id);
                self.resume_deferred_reload(id, run);
            }
            self.advance(id, Some(path));
        }
    }

    pub(in crate::plugin_bridge) fn settle_staged_peers(&mut self, id: PluginId) {
        if let Some(attempt) = self.manifest_attempts.get(&id) {
            let rejected = std::mem::take(&mut *attempt.rejected_peers.lock().unwrap());
            if let Some(clients) = self.builds.deferred.get_mut(&id) {
                clients.retain(|client| !rejected.contains(client));
            }
            for client in rejected {
                if self
                    .attaching
                    .get(&(id, client))
                    .is_some_and(|cache| cache.showing_build)
                {
                    self.show_attachment_build(id, client, Some("Plugin peer failed to start"));
                }
                self.discard_attachment(id, client, "Plugin peer failed to start");
            }
        }
        if self.builds.replacing.remove(&id) {
            self.advance(id, None);
        }
    }

    pub(super) fn advance(&mut self, id: PluginId, path: Option<PathBuf>) {
        if let Some(path) = path {
            self.start_next(&path);
        }
        if !self.builds.busy(id)
            && let Some(clients) = self.builds.deferred.remove(&id)
        {
            for client in clients {
                self.prepare_attachment(id, client);
            }
        }
    }

    fn publish(&mut self, attempt: Attempt, mut selection: Selection, build: bool) -> Result<()> {
        let Attempt { id, purpose, .. } = attempt;
        if build && let Err(error) = &selection.runner {
            let path = selection
                .config
                .manifest
                .as_ref()
                .map(|m| m.identity())
                .or_else(|| {
                    error
                        .downcast_ref::<yinz_config::plugin_manifest::ManifestFileError>()
                        .map(|e| e.selected.clone())
                })
                .unwrap_or_else(|| selection.config.path.clone());
            let target = match &selection.config.location {
                RunPluginLocation::Git(source) => source.descriptor(),
                _ => Url::from_file_path(&path)
                    .map(String::from)
                    .unwrap_or_else(|_| path.display().to_string()),
            };
            let reason = error
                .downcast_ref::<yinz_config::plugin_manifest::ManifestFileError>()
                .filter(|file| file.is_build_program())
                .map_or_else(|| format!("{error:#}"), ToString::to_string)
                .escape_debug()
                .to_string();
            let diagnostic = background_plugins::build_diagnostic(&path, &target, &reason);
            let marker = selection.marker.as_deref().unwrap_or_default();
            log::error!("{marker} {diagnostic}");
            if let Purpose::Attach(client) = purpose {
                self.show_attachment_build(
                    id,
                    client,
                    Some(&format!("Build failed for plugin_{id}")),
                );
                self.discard_attachment(id, client, &diagnostic);
                // Preserve a failed reload while its live generation still serves.
                if self.builds.errors.contains_key(&id)
                    && !self.builds.attach_errors.contains(&id)
                    && self.plugin_map.lock().unwrap().has_available_instance(id)
                {
                    return Ok(());
                }
                self.builds.attach_errors.insert(id);
                self.builds.errors.insert(id, diagnostic);
                return Ok(());
            }
            if matches!(purpose, Purpose::Reload(_))
                && self.plugin_map.lock().unwrap().has_available_instance(id)
            {
                self.builds.attach_errors.remove(&id);
                self.builds.errors.insert(id, diagnostic);
                return Ok(());
            }
            selection.runner = Err(anyhow!("{marker} {diagnostic}"));
        }
        if self.builds.attach_errors.contains(&id) || !matches!(purpose, Purpose::Attach(_)) {
            self.builds.clear_error(id);
        }
        match purpose {
            Purpose::Initial(context) => self.dispatch_initial(*context, selection),
            Purpose::Reload(caller) => {
                if let Some(caller) = caller {
                    self.plugin_callers.insert(id, caller);
                }
                self.replace_prepared(id, selection)?;
            },
            Purpose::Attach(client) => {
                self.dispatch_attachment(id, client, selection);
                // Dispatch consumes the cache unless the client or plugin vanished.
                self.discard_attachment(id, client, "Attachment unavailable before pipe delivery");
            },
        }
        Ok(())
    }
}
