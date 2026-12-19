use crate::plugin_bridge::LoadingContext;
use crate::plugin_map::{PluginEnv, PluginMap, RunningPlugin, CANCELLED_BY_HOST};
use crate::plugin_panes::Surface;
use crate::runner::{Entry, PreparedEntry, Runner};
use crate::{ClientId, PluginId};
use std::{
    collections::{HashMap, HashSet},
    fs,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
};
use yinz_bus::{loading_indication::LoadingIndication, thread_bus::ThreadSenders};
use yinz_runtime::errors::prelude::*;
use yinz_storage::data_access::DataAccess;
use yinz_types::{internal_ids::TabId, pane_size::Size};
use {
    yinz_config::plugins::PluginConfig, yinz_types::data::InputMode,
    yinz_types::input::command::TerminalAction, yinz_types::input::keybinds::Keybinds,
    yinz_types::input::plugins::PluginAliases,
};

fn create_plugin_fs_entries(plugin_own_data_dir: &PathBuf, plugin_own_cache_dir: &PathBuf) {
    // Prepare the roots used by permission-gated filesystem commands.
    // We create them here to get expressive error messages in case they fail.
    if let Err(e) = fs::create_dir_all(plugin_own_data_dir) {
        log::error!("Failed to create plugin data dir: {}", e);
    };
    if let Err(e) = fs::create_dir_all(plugin_own_cache_dir) {
        log::error!("Failed to create plugin cache dir: {}", e);
    }
}

#[derive(Debug, Default)]
pub(crate) struct ManifestAttempt {
    pub marker: std::sync::OnceLock<String>,
    pub tag: std::sync::OnceLock<Arc<str>>,
    // Attachments join the same load. Its replay may run before or after
    // another attachment has registered a working copy.
    pub attachment: Mutex<AttachmentFailure>,
    // A rejected peer and a client outside the snapshot both lack a map
    // entry. Only the latter still needs an attachment after replay.
    pub rejected_peers: Mutex<HashSet<ClientId>>,
}

#[derive(Debug, Default)]
pub(crate) enum AttachmentFailure {
    #[default]
    None,
    Pending(String),
    Published,
}

#[derive(Debug)]
struct StartError {
    message: String,
    tag: Option<Arc<str>>,
}

impl std::fmt::Display for StartError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

pub(crate) fn report_peer_failure(
    id: PluginId,
    load: Option<u64>,
    client: ClientId,
    error: &anyhow::Error,
) -> Option<String> {
    let message = format!("plugin {id} load {load:?} peer client {client} failed: {error:#}");
    if let Some(tag) = error
        .downcast_ref::<StartError>()
        .and_then(|e| e.tag.as_deref())
    {
        crate::plugin_process::publish_error(tag, &message);
        Some(message)
    } else {
        log::error!("{message}");
        None
    }
}

pub(crate) fn script_start_error(config: &PluginConfig) -> String {
    if let Some(selection) = &config.manifest
        && let Some(name) = &selection.runner
    {
        return format!(
            "failed to start {} with runner {name:?}",
            selection.identity().display()
        );
    }
    format!(
        "failed to start the script plugin at '{}'",
        config.path.display()
    )
}

/// What a pane declaration amounts to, in the words of the errors below.
pub(crate) fn describe_pane(declared: bool) -> &'static str {
    if declared {
        "a pane"
    } else {
        "no pane"
    }
}

/// The error for an instance whose entry file no longer declares what its plugin was loaded
/// with.
fn pane_declaration_changed(loaded: bool, declared: bool) -> String {
    format!(
        "the entry file's pane declaration changed since the plugin was loaded (loaded with {}, \
         the file now declares {}); reload the plugin to apply it",
        describe_pane(loaded),
        describe_pane(declared)
    )
}

#[derive(Debug)]
struct ReselectReloadOwner;

impl std::fmt::Display for ReselectReloadOwner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("shared reload owner changed before Load admission")
    }
}

impl std::error::Error for ReselectReloadOwner {}

pub struct PluginLoader {
    reload_owner_preference: Option<ClientId>,
    reload_actor: Option<(ClientId, bool)>,
    initial_client: ClientId,
    runner: Arc<dyn Runner>,
    pub(crate) current_registry: crate::runner_registry::CurrentRegistry,
    pub(crate) registry: Arc<crate::runner_registry::RunnerRegistry>,
    pub(crate) worker_image:
        Option<std::sync::Arc<crate::plugin_authoring::worker::PinnedExecutable>>,
    #[cfg(test)]
    owned_steel: bool,
    #[cfg(test)]
    strict_peer: Option<PathBuf>,
    #[cfg(test)]
    steel_fixture: Option<PathBuf>,
    paths: Arc<yinz_runtime::RuntimePaths>,
    web: crate::web_host::WebHost,
    panes: crate::plugin_panes::PluginPanes,
    /// The entry source the prepare step read for the pane declaration, so the module
    /// evaluated is the one that was scanned. Shared rather than copied: the load evaluates it
    /// once for every connected client.
    prefetched_source: Option<PreparedEntry>,
    /// The pane declaration the prepare step scanned in `prefetched_source`.
    prefetched_declaration: Option<bool>,
    pick_request: Option<yinz_types::pick::PickRequest>,
    pick_cancelled: Option<Arc<AtomicBool>>,
    pick_opening: Option<Arc<AtomicBool>>,
    plugin_id: PluginId,
    load_id: Option<u64>,
    manifest_attempt: Arc<ManifestAttempt>,
    client_id: ClientId,
    plugin_cwd: PathBuf,
    plugin_own_data_dir: PathBuf,
    temporary_data_dir: Arc<yinz_runtime::owned_dir::OwnedDir>,
    plugin_own_cache_dir: PathBuf,
    plugin_config: PluginConfig,
    data_owner: url::Url,
    tab_index: Option<TabId>,
    path_to_default_shell: PathBuf,
    session_env_vars: std::collections::BTreeMap<String, String>,
    server_session: crate::ServerSession,
    log_roots: Arc<Mutex<crate::LogRoots>>,
    plugin_aliases: Arc<Mutex<PluginAliases>>,
    default_shell: Option<TerminalAction>,
    layout_dir: Option<PathBuf>,
    user_plugin_dir: Option<PathBuf>,
    site_plugin_dir: Option<PathBuf>,
    yinz_data_dir: PathBuf,
    default_mode: InputMode,
    keybinds: Keybinds,
    configuration_version: u64,
    _pending_configuration: Arc<crate::plugin_map::PendingConfiguration>,
    data_access: Arc<DataAccess>,
    watch_generations: super::plugin_map::WatchGenerations,
    size: Size,
    cancel: Arc<AtomicBool>,
    client_cancel: Arc<AtomicBool>,
    client_cancellations: Arc<Mutex<HashMap<ClientId, Arc<AtomicBool>>>>,
    loading_indication: LoadingIndication,
    senders: ThreadSenders,
    plugin_map: Arc<Mutex<PluginMap>>,
    connected_clients: Option<Arc<Mutex<Vec<ClientId>>>>,
    #[cfg(test)]
    pub(crate) before_register: Option<Box<dyn FnOnce() + Send>>,
    #[cfg(test)]
    pub(crate) after_peer_snapshot: Option<Box<dyn FnOnce() + Send>>,
}

impl PluginLoader {
    pub fn new(
        loading_context: LoadingContext,
        senders: ThreadSenders,
        plugin_map: Arc<Mutex<PluginMap>>,
        connected_clients: Arc<Mutex<Vec<ClientId>>>,
    ) -> Self {
        let loading_indication = LoadingIndication::new("".into());
        create_plugin_fs_entries(
            &loading_context.plugin_own_data_dir,
            &loading_context.plugin_own_cache_dir,
        );
        Self {
            reload_owner_preference: None,
            reload_actor: None,
            initial_client: loading_context.client_id,
            #[cfg(test)]
            owned_steel: loading_context.owned_steel,
            #[cfg(test)]
            strict_peer: loading_context.strict_peer.clone(),
            #[cfg(test)]
            steel_fixture: loading_context.steel_fixture.clone(),
            worker_image: loading_context.worker_image.clone(),
            paths: loading_context.paths.clone(),
            web: loading_context.web.clone(),
            yinz_data_dir: loading_context.yinz_data_dir.clone(),
            runner: loading_context.runner,
            current_registry: loading_context.current_registry,
            registry: loading_context.registry,
            panes: loading_context.panes,
            prefetched_source: loading_context.prefetched_source,
            prefetched_declaration: loading_context.prefetched_declaration,
            pick_request: loading_context.pick_request,
            pick_cancelled: loading_context.pick_cancelled,
            pick_opening: loading_context.pick_opening,
            plugin_id: loading_context.plugin_id,
            // Initial copies share one immutable selection. A later attachment
            // prepares its own source and must never borrow the primary's tag.
            manifest_attempt: loading_context
                .pane_ticket
                .and(loading_context.manifest_attempt)
                .unwrap_or_default(),
            load_id: loading_context.pane_ticket.map(|ticket| ticket.load_id),
            client_id: loading_context.client_id,
            plugin_cwd: loading_context.plugin_cwd,
            plugin_own_data_dir: loading_context.plugin_own_data_dir,
            temporary_data_dir: loading_context.temporary_data_dir,
            plugin_own_cache_dir: loading_context.plugin_own_cache_dir,
            plugin_config: loading_context.plugin_config,
            data_owner: loading_context.data_owner,
            tab_index: loading_context.tab_index,
            path_to_default_shell: loading_context.path_to_default_shell,
            session_env_vars: loading_context.session_env_vars,
            server_session: loading_context.server_session,
            log_roots: loading_context.log_roots,
            plugin_aliases: loading_context.plugin_aliases,
            default_shell: loading_context.default_shell,
            layout_dir: loading_context.layout_dir,
            user_plugin_dir: loading_context.user_plugin_dir,
            site_plugin_dir: loading_context.site_plugin_dir,
            default_mode: loading_context.default_mode,
            keybinds: loading_context.keybinds,
            configuration_version: loading_context.configuration_version,
            _pending_configuration: loading_context.pending_configuration,
            data_access: loading_context.data_access,
            watch_generations: loading_context.watch_generations,
            size: loading_context.size,
            cancel: loading_context.cancel,
            client_cancel: loading_context.client_cancel,
            client_cancellations: loading_context.client_cancellations,

            senders,
            plugin_map,
            connected_clients: Some(connected_clients),
            loading_indication,
            #[cfg(test)]
            before_register: None,
            #[cfg(test)]
            after_peer_snapshot: None,
        }
    }

    pub fn without_connected_clients(mut self) -> Self {
        self.connected_clients = None;
        self
    }

    pub(crate) fn start_replacement(&mut self) -> (ClientId, Result<()>) {
        if self.plugin_config.is_shared() {
            self.reload_owner_preference = Some(self.client_id);
        }
        let result = self.start_plugin();
        let owner = if self.reload_owner_preference.is_some() {
            self.client_id
        } else {
            self.initial_client
        };
        (owner, result)
    }

    fn reload_owner(&self) -> Option<(ClientId, bool)> {
        let preferred = self.reload_owner_preference?;
        let clients = self.connected_clients.as_ref()?.lock().unwrap();
        let is_live = |client| self.senders.session.owns_attachment(client);
        if clients.contains(&preferred) && is_live(preferred) {
            return Some((preferred, true));
        }
        Some(
            clients
                .iter()
                .copied()
                .find(|client| is_live(*client))
                .map_or((preferred, false), |client| (client, true)),
        )
    }

    pub fn start_plugin(&mut self) -> Result<()> {
        loop {
            self.reload_actor = self.reload_owner();
            if let Some((owner, _)) = self.reload_actor {
                self.client_id = owner;
            }
            match self.start_plugin_once() {
                Err(error) if error.is::<ReselectReloadOwner>() => continue,
                result => return result,
            }
        }
    }

    fn start_plugin_once(&mut self) -> Result<()> {
        if self.prefetched_source.is_none()
            && self.runner.grants().is_none()
            && let Some(runner) = self.registry.select(&mut self.plugin_config, None)?
        {
            anyhow::ensure!(
                runner.build().is_none(),
                "manifest requires build preparation"
            );
            self.runner = runner;
        }
        {
            let mut plugin_map = self.plugin_map.lock().unwrap();
            anyhow::ensure!(
                plugin_map.load_is_current(self.plugin_id, &self.cancel),
                CANCELLED_BY_HOST
            );
            // An attachment can initialize this client before the initial load reaches its peers.
            if plugin_map.contains(self.plugin_id, self.client_id) {
                drop(plugin_map);
                return self.clone_instance_for_other_clients();
            }
            let resolved_source_path = plugin_map
                .reload_metadata(self.plugin_id)
                .filter(|metadata| {
                    metadata.config.path == self.plugin_config.path
                        && metadata.config.location == self.plugin_config.location
                })
                .and_then(|metadata| metadata.resolved_source_path);
            plugin_map.remember_plugin(
                self.plugin_id,
                super::plugin_map::PluginMetadata {
                    config: self.plugin_config.clone(),
                    data_owner: self.data_owner.clone(),
                    resolved_source_path,
                    cache_dir: self.plugin_own_cache_dir.clone(),
                    cwd: self.plugin_cwd.clone(),
                    tab_index: self.tab_index,
                    size: (self.size.rows, self.size.cols),
                    owner_client_id: self.client_id,
                },
            );
        }
        if self
            .plugin_config
            .path
            .extension()
            .and_then(|ext| ext.to_str())
            == Some("lua")
        {
            anyhow::bail!("Lua plugins are no longer supported; migrate to Steel Scheme");
        }
        self.start_script_plugin()
    }

    fn start_script_plugin(&mut self) -> Result<()> {
        // `/tmp` is shared by every plugin of this user, and by no one else.
        yinz_runtime::shared::ensure_secure_dir(self.paths.plugin_tmp_dir())
            .context("failed to secure plugin tmp dir")?;
        if self.script_client_disconnected() {
            return self.clone_instance_for_other_clients();
        }
        let err_context = || StartError {
            message: script_start_error(&self.plugin_config),
            tag: self.manifest_attempt.tag.get().cloned(),
        };
        self.loading_indication.override_previous_error();
        // A load, and the instances it clones for the other clients, evaluate the source its
        // declaration was scanned from. An instance for a client attaching to a running plugin
        // reads the entry again, as it always has, so that it runs what is on disk.
        #[cfg(test)]
        {
            use crate::plugin_process::preparation_observation as trace;
            trace::record(&self.plugin_config.path, || trace::Event::Loader {
                plugin: self.plugin_id,
                client: self.client_id,
                ticket: self.load_id,
                scanned: self.prefetched_declaration,
                prefetch: self.prefetched_source.as_ref().map(trace::Input::prepared),
                thread: std::thread::current().id(),
            });
        }
        let fresh;
        let prepared = match &self.prefetched_source {
            Some(selected) => selected,
            None => {
                let entry = self.runner.read_entry(
                    &self.plugin_config,
                    [
                        self.user_plugin_dir.as_deref(),
                        self.site_plugin_dir.as_deref(),
                    ],
                    &self.yinz_data_dir,
                )?;
                fresh = self
                    .check_declaration_unchanged(entry)
                    .with_context(err_context)?;
                &fresh
            },
        };

        let mut plugin_env = self.create_plugin_env();
        plugin_env.resolved_source_path = self.runner.resolved_source_path(&prepared.path);
        {
            let mut plugin_map = self.plugin_map.lock().unwrap();
            anyhow::ensure!(
                plugin_map.load_is_current(self.plugin_id, &self.cancel),
                CANCELLED_BY_HOST
            );
            if let Some(mut metadata) = plugin_map.reload_metadata(self.plugin_id) {
                metadata.resolved_source_path = plugin_env.resolved_source_path.clone();
                plugin_map.remember_plugin(self.plugin_id, metadata);
            }
        }
        let subscriptions = plugin_env.subscriptions.clone();
        #[cfg(test)]
        let registration;
        let running = {
            let client_cancel = if self.plugin_config.is_shared() {
                Arc::default()
            } else {
                self.client_cancel.clone()
            };
            let mut process = match super::plugin_process::PluginProcess::start(
                self.runner
                    .spec(prepared, &self.registry)
                    .with_context(err_context)?,
                plugin_env,
                client_cancel,
            ) {
                Ok(process) => process,
                Err(_) if self.reload_owner() != self.reload_actor => {
                    return Err(ReselectReloadOwner.into());
                },
                Err(_) if self.script_client_disconnected() => {
                    return self.clone_instance_for_other_clients();
                },
                Err(error) => return Err(error).with_context(err_context),
            };
            if self.reload_owner() != self.reload_actor {
                process.dispose_with_cleanup(false);
                return Err(ReselectReloadOwner.into());
            }
            #[cfg(test)]
            process
                .probe
                .record(crate::plugin_process::describe_observation::Event::Initialized);
            let declaration = self.check_pane_declaration(prepared, &mut process);
            if self.reload_owner() != self.reload_actor {
                process.dispose_with_cleanup(false);
                return Err(ReselectReloadOwner.into());
            }
            if let Err(error) = declaration {
                process.dispose_with_cleanup(false);
                return Err(error).with_context(err_context);
            }
            let workers_started = (|| -> Result<()> {
                if process.env().surface != Surface::Headless {
                    process.env().require_startup_capability("render")?;
                    #[cfg(test)]
                    crate::plugin_process::preparation_observation::capability(&process, "render");
                }
                let names = self.runner.worker_names(prepared, &mut process)?;
                if !names.is_empty() {
                    process.env().require_startup_capability("workers")?;
                    #[cfg(test)]
                    crate::plugin_process::preparation_observation::capability(&process, "workers");
                }
                self.start_workers(process.env(), prepared, names)
            })();
            if let Err(error) = workers_started {
                process.dispose_with_cleanup(false);
                if self.script_client_disconnected() {
                    return self.clone_instance_for_other_clients();
                }
                return Err(error).with_context(err_context);
            }
            #[cfg(test)]
            {
                registration = process.probe.clone();
            }
            RunningPlugin::new(process, self.size.rows, self.size.cols)
        };
        let plugin = Arc::new(Mutex::new(running));
        #[cfg(test)]
        if let Some(before_register) = self.before_register.take() {
            before_register();
        }
        // Inserted before `load` runs, so that host commands issued from `load` can find it.
        let previous = {
            let mut plugin_map = self.plugin_map.lock().unwrap();
            let load_is_current = plugin_map.load_is_current(self.plugin_id, &self.cancel);
            // AddClient must take this lock to make a joining client eligible.
            let reselect = self.reload_owner() != self.reload_actor;
            if !load_is_current || reselect || self.script_client_disconnected() {
                drop(plugin_map);
                #[cfg(test)]
                registration.record(
                    crate::plugin_process::describe_observation::Event::RegistrationSkipped,
                );
                let mut running = plugin.lock().unwrap();
                running.mark_failed();
                running.dispose();
                drop(running);
                anyhow::ensure!(load_is_current, CANCELLED_BY_HOST);
                if reselect {
                    return Err(ReselectReloadOwner.into());
                }
                return self.clone_instance_for_other_clients();
            }
            let snapshots = plugin_map.client_configurations.lock().unwrap();
            let detached_replacement = matches!(self.reload_actor, Some((_, false)));
            let snapshot = if detached_replacement {
                snapshots.get(&ClientId::NONE)
            } else {
                snapshots.get(&self.client_id)
            };
            if let Some((version, configuration)) = snapshot {
                // Older updates must not overwrite the bridge defaults captured by a newer context.
                if *version > self.configuration_version
                    || self.client_id != self.initial_client
                    || detached_replacement
                {
                    configuration.apply_to(&mut plugin.lock().unwrap());
                }
            }
            drop(snapshots);
            let register = || {
                plugin_map.insert(
                    self.plugin_id,
                    self.client_id,
                    plugin.clone(),
                    subscriptions,
                )
            };
            let previous = if let Some((owner, true)) = self.reload_actor {
                let Some(previous) = self.senders.session.with_attachment(owner, register) else {
                    drop(plugin_map);
                    let mut running = plugin.lock().unwrap();
                    running.mark_failed();
                    running.dispose();
                    return Err(ReselectReloadOwner.into());
                };
                previous
            } else {
                register()
            };
            #[cfg(test)]
            registration.record(crate::plugin_process::describe_observation::Event::Registered);
            previous
        };
        if let Some((previous, _)) = previous {
            previous.lock().unwrap().dispose();
        }
        let loaded = {
            let mut running = plugin.lock().unwrap();
            let generation = running.generation();
            let instance = running.instance_id;
            running
                .load(&self.plugin_config.initial_userspace_configuration)
                .with_context(|| {
                    format!(
                        "plugin {} client {} generation {generation:?} instance {instance:?}",
                        self.plugin_id, self.client_id
                    )
                })
                .with_context(err_context)
        };
        if loaded.is_err()
            || self.cancel.load(Ordering::Acquire)
            || self.script_client_disconnected()
        {
            {
                let mut running = plugin.lock().unwrap();
                running.mark_failed();
                running.dispose();
            }
            {
                let mut map = self.plugin_map.lock().unwrap();
                // A load callback can register before it fails. Once removed, this
                // instance cannot be matched by the bridge's crash handler.
                if map
                    .remove_matching_instance(self.plugin_id, &plugin)
                    .is_some()
                    && loaded.is_err()
                    && self.plugin_config.manifest.is_some()
                    && map.load_is_current(self.plugin_id, &self.cancel)
                {
                    crate::plugin_bridge::reset_manifest_registrations(
                        &self.senders,
                        self.plugin_id,
                        map.has_available_instance(self.plugin_id)
                            .then_some(self.client_id),
                    );
                }
            }
            anyhow::ensure!(!self.cancel.load(Ordering::Acquire), CANCELLED_BY_HOST);
            if self.script_client_disconnected() {
                return self.clone_instance_for_other_clients();
            }
        }
        loaded?;

        self.clone_instance_for_other_clients()?;
        Ok(())
    }

    /// An instance that read the entry again must find the declaration the plugin's pane was
    /// decided on. The plugin has one surface for every client, so an entry whose declaration
    /// changed since the plugin was loaded can only take effect through a reload. Keeping the
    /// loaded entry instead would not do: the instance would pair it with the imports as they
    /// are now, a version of the plugin that never existed on disk.
    ///
    /// An entry Steel cannot read is left to evaluation, which names its syntax error: what such
    /// source declares is only a guess, and a mismatch of the guess would hide that error.
    fn check_declaration_unchanged(&self, entry: Entry) -> Result<PreparedEntry> {
        let loaded = self.panes.lock().unwrap().scanned(self.plugin_id);
        let prepared = self.runner.prepare(entry, loaded.is_some())?;
        if let (Some(loaded), Some(declaration)) = (loaded, &prepared.declaration) {
            let declared =
                declaration.applies(self.plugin_config.initial_userspace_configuration.inner());
            if declared != loaded {
                bail!("{}", pane_declaration_changed(loaded, declared));
            }
        }
        Ok(prepared)
    }

    /// The evaluated module must declare what the prepare step's scan found: a declaration
    /// inside `begin` or `when`, in an imported module or made by a macro is invisible to the
    /// scan, and the plugin's pane was already decided without it.
    ///
    /// A load checks against the scan of the source it evaluates. Another client's instance,
    /// which read the entry again and found the same declaration there, checks against the
    /// plugin's.
    fn check_pane_declaration(
        &self,
        prepared: &PreparedEntry,
        process: &mut super::plugin_process::PluginProcess,
    ) -> Result<()> {
        if !prepared.confirm_if_scanned {
            return Ok(());
        }
        let scanned = self
            .prefetched_declaration
            .or_else(|| self.panes.lock().unwrap().scanned(self.plugin_id));
        let Some(scanned) = scanned else {
            return Ok(());
        };
        let evaluated = self.runner.pane_declared(
            process,
            self.plugin_config.initial_userspace_configuration.inner(),
        )?;
        #[cfg(test)]
        process.probe.record(
            crate::plugin_process::describe_observation::Event::Comparing(scanned, evaluated),
        );
        if evaluated != scanned {
            bail!("{}", self.runner.mismatch(scanned, evaluated));
        }
        #[cfg(test)]
        process
            .probe
            .record(crate::plugin_process::describe_observation::Event::Matched);
        Ok(())
    }

    fn script_client_disconnected(&self) -> bool {
        !self.plugin_config.is_shared()
            && (self.client_cancel.load(Ordering::Acquire)
                || self
                    .senders
                    .session
                    .resolve_client(ClientId::new(self.client_id.get()))
                    .is_some_and(|current| {
                        current.generation().is_some() && current != self.client_id
                    }))
    }

    #[cfg(test)]
    pub(crate) fn role_envs(&self) -> [PluginEnv; 2] {
        let mut parent = self.create_plugin_env();
        parent.resolved_source_path = Some(parent.plugin_config.path.clone());
        let worker = self.worker_env(&parent);
        [parent, worker]
    }

    fn start_workers(
        &self,
        parent: &PluginEnv,
        prepared: &PreparedEntry,
        names: Vec<String>,
    ) -> Result<()> {
        use std::{
            sync::mpsc::{self, RecvTimeoutError},
            time::{Duration, Instant},
        };

        if names.is_empty() {
            return Ok(());
        }
        let workers = parent
            .workers
            .as_ref()
            .context("missing parent worker registry")?;
        // Only manifest launches need admission. Give the whole roster one
        // 30-second handshake budget plus dispatch margin, including spawning.
        let admission = parent.fixed_grants.then(|| {
            let (sender, receiver) = mpsc::channel();
            (sender, receiver, Instant::now() + Duration::from_secs(35))
        });
        let mut seen = HashSet::new();
        for name in names {
            if !seen.insert(name.clone()) {
                continue;
            }
            let spec = self.runner.spec(prepared, &self.registry)?;
            let env = self.worker_env(parent);
            if let Some((sender, _, _)) = &admission {
                workers.spawn_with_startup(
                    name,
                    spec,
                    env,
                    prepared.guard.clone(),
                    Some(sender.clone()),
                )?;
            } else {
                workers.spawn(name, spec, env, prepared.guard.clone())?;
            }
        }
        let Some((sender, receiver, deadline)) = admission else {
            return Ok(());
        };
        drop(sender);
        // No registry or map lock is held while the children negotiate.
        let mut remaining = seen.len();
        while remaining > 0 {
            anyhow::ensure!(
                !self.cancel.load(Ordering::Acquire) && !self.script_client_disconnected(),
                CANCELLED_BY_HOST
            );
            let wait = deadline.saturating_duration_since(Instant::now());
            anyhow::ensure!(!wait.is_zero(), "manifest worker Ready deadline exceeded");
            match receiver.recv_timeout(wait.min(Duration::from_millis(50))) {
                Ok(result) => {
                    result?;
                    remaining -= 1;
                },
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => bail!("manifest worker exited before Ready"),
            }
        }
        Ok(())
    }

    fn worker_env(&self, parent: &PluginEnv) -> PluginEnv {
        let mut env = self.create_plugin_env();
        env.instance_id = parent.instance_id;
        env.permissions = parent.permissions.clone();
        env.permissions_requested = parent.permissions_requested.clone();
        env.resolved_source_path = parent.resolved_source_path.clone();
        env.workers = parent.workers.clone();
        env
    }

    /// Whether the plugin has a pane, decided by the prepare step before this load was queued.
    fn surface(&self) -> Surface {
        self.panes
            .lock()
            .unwrap()
            .surface(self.plugin_id)
            .unwrap_or_else(|| {
                log::error!(
                    "plugin {} is loading before its pane declaration was read; it runs headless",
                    self.plugin_id
                );
                Surface::Headless
            })
    }

    fn create_plugin_env(&self) -> PluginEnv {
        // Read before the literal: a guard taken inside it would be held to its end.
        let background = self.panes.lock().unwrap().background(self.plugin_id);
        let surface = self.surface();
        let grants = self
            .runner
            .grants()
            .map(|permissions| permissions.iter().copied().collect());
        PluginEnv {
            client_configurations: self
                .plugin_map
                .lock()
                .unwrap()
                .client_configurations
                .clone(),
            builtin_sdk: false,
            detached_callback_owner: None,
            current_registry: self.current_registry.clone(),
            fixed_grants: grants.is_some(),
            registry: self.registry.clone(),
            worker_image: self.worker_image.clone(),
            manifest_attempt: self.manifest_attempt.clone(),
            runner: None,
            paths: self.paths.clone(),
            issued_actors: Default::default(),
            web: self.web.clone(),
            web_pending: Default::default(),
            yinz_data_dir: self.yinz_data_dir.clone(),
            background,
            surface,
            panes: self.panes.clone(),
            pick_request: self.pick_request.clone(),
            pick_cancelled: self.pick_cancelled.clone(),
            pick_opening: self.pick_opening.clone(),

            plugin_id: self.plugin_id,
            instance_id: Default::default(),
            unavailable: Default::default(),
            cancel: self.cancel.clone(),
            cancel_tripped: Arc::new(AtomicBool::new(false)),
            palette_request: None,
            generation: None,
            session_preparations: Default::default(),
            workers: None,
            client_id: self.client_id,
            owner_client_id: self.client_id,
            plugin_config: self.plugin_config.clone(),
            data_owner: self.data_owner.clone(),
            permissions: Arc::new(Mutex::new(grants)),
            permissions_requested: Arc::new(AtomicBool::new(false)),
            senders: self.senders.clone(),
            plugin_own_data_dir: self.plugin_own_data_dir.clone(),
            temporary_data_dir: Some(self.temporary_data_dir.clone()),
            data_access: self.data_access.clone(),
            watch_generations: self.watch_generations.clone(),
            plugin_own_cache_dir: self.plugin_own_cache_dir.clone(),
            tab_index: self.tab_index,
            path_to_default_shell: self.path_to_default_shell.clone(),
            default_shell: self.default_shell.clone(),
            plugin_cwd: self.plugin_cwd.clone(),
            filesystem_watcher: None,
            session_env_vars: self.session_env_vars.clone(),
            server_session: self.server_session.clone(),
            log_roots: self.log_roots.clone(),
            plugin_aliases: self.plugin_aliases.clone(),
            input_pipes_to_unblock: Arc::new(Mutex::new(HashSet::new())),
            input_pipes_to_block: Arc::new(Mutex::new(HashSet::new())),
            layout_dir: self.layout_dir.clone(),
            user_plugin_dir: self.user_plugin_dir.clone(),
            #[cfg(test)]
            owned_steel: self.owned_steel,
            #[cfg(test)]
            reduced_steel: false,
            #[cfg(test)]
            strict_peer: self.strict_peer.clone(),
            #[cfg(test)]
            steel_fixture: self.steel_fixture.clone(),
            resolved_source_path: None,
            default_mode: self.default_mode,
            subscriptions: Arc::new(Mutex::new(HashSet::new())),
            keybinds: self.keybinds.clone(),
            intercepting_key_presses: false,
        }
    }

    pub fn clone_instance_for_other_clients(&mut self) -> Result<()> {
        if self.plugin_config.is_shared() {
            // a shared plugin has exactly one instance for the whole session, owned by the client
            // that loaded it
            return Ok(());
        }
        let Some(connected_clients) = self.connected_clients.as_ref() else {
            return Ok(());
        };
        let connected_clients: Vec<ClientId> =
            connected_clients.lock().unwrap().iter().copied().collect();
        #[cfg(test)]
        if let Some(after_snapshot) = self.after_peer_snapshot.take() {
            after_snapshot();
        }
        if !connected_clients.is_empty() {
            self.connected_clients = None; // so we don't have infinite loops
            let primary_client = self.client_id;
            let mut peer_failure = None;
            for client_id in connected_clients {
                if client_id == primary_client {
                    // don't reload the plugin once more for ourselves
                    continue;
                }
                let client_cancel = self
                    .client_cancellations
                    .lock()
                    .unwrap()
                    .get(&client_id)
                    .cloned();
                let Some(client_cancel) = client_cancel else {
                    continue;
                };
                self.client_id = client_id;
                self.client_cancel = client_cancel;
                if let Err(error) = self.start_plugin() {
                    self.manifest_attempt
                        .rejected_peers
                        .lock()
                        .unwrap()
                        .insert(client_id);
                    if peer_failure.is_none() {
                        peer_failure = Some((client_id, error));
                    } else {
                        report_peer_failure(self.plugin_id, self.load_id, client_id, &error);
                    }
                }
            }
            if let Some((client, error)) = peer_failure {
                // Like a failed later attachment, a failed peer must not fail surviving
                // instances. The outer load/reload completion replays cached work once,
                // after all peers have been attempted. A deferred primary is still live:
                // its generation-scoped completion/failure and deadline remain authoritative.
                let map = self.plugin_map.lock().unwrap();
                let survives = map.load_is_current(self.plugin_id, &self.cancel)
                    && map.has_available_instance(self.plugin_id)
                    && (!self.web.is_target(self.plugin_id)
                        || self.web.selected(self.plugin_id).is_some());
                drop(map);
                if !survives {
                    return Err(error)
                        .with_context(|| format!("no available primary or peer survived initialization (peer client {client})"));
                }
                report_peer_failure(self.plugin_id, self.load_id, client, &error);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "unit/plugin_loader.rs"]
mod tests;
