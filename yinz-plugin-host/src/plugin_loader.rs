use crate::plugin_bridge::LoadingContext;
use crate::plugin_map::{PluginEnv, PluginMap, RunningPlugin, CANCELLED_BY_HOST};
use crate::plugin_panes::Surface;
use crate::{ClientId, PluginId};
use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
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
    yinz_types::input::layout::RunPluginLocation, yinz_types::input::plugins::PluginAliases,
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

/// Keep the selected entry and its publication lock together through prefetch,
/// client cloning and each asynchronous named worker's first evaluation.
#[derive(Clone, Debug)]
pub(crate) struct ScriptSource {
    pub(crate) path: PathBuf,
    pub(crate) source: Arc<str>,
    guard: Option<Arc<fs::File>>,
}

impl ScriptSource {
    fn installed(path: PathBuf, guard: Option<Arc<fs::File>>) -> Result<Self> {
        let source = yinz_steel::modules::SourceRoot::file(&path, None)?.read_entry()?;
        Ok(Self {
            path,
            source: source.into(),
            guard,
        })
    }
}

#[cfg(test)]
thread_local! {
    pub(crate) static BEFORE_SOURCE_LOCK: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
}

pub(crate) fn script_start_error(config: &PluginConfig) -> String {
    format!(
        "failed to start the script plugin at '{}'",
        config.path.display()
    )
}

pub(crate) fn script_source<'a>(
    plugin_config: &'a PluginConfig,
    directories: impl IntoIterator<Item = &'a Path>,
    data_dir: &Path,
) -> Result<ScriptSource> {
    use yinz_steel_builtins::{builtin_path, source_read_guard};

    // Initial lock and missing-builtin diagnostics precede the loader's
    // startup context. Only the subsequent lookup and read get that context.
    let initial = match &plugin_config.location {
        RunPluginLocation::Yinz(tag) if plugin_config.is_builtin() => {
            let tag = tag.to_string();
            let path = builtin_path(data_dir, &tag)?;
            let guard = source_read_guard(&path)?.map(Arc::new);
            return builtin_path(data_dir, &tag)
                .and_then(|path| ScriptSource::installed(path, guard))
                .with_context(|| script_start_error(plugin_config));
        },
        RunPluginLocation::File(path) => source_read_guard(path)?.map(Arc::new),
        _ => None,
    };
    resolve_script_source(plugin_config, directories, initial)
        .with_context(|| script_start_error(plugin_config))
}

fn resolve_script_source<'a>(
    plugin_config: &'a PluginConfig,
    directories: impl IntoIterator<Item = &'a Path>,
    direct_guard: Option<Arc<fs::File>>,
) -> Result<ScriptSource> {
    use yinz_steel_builtins::{source_path, source_read_guard};

    // A direct installed URL may only exist in the session's retained tree.
    if let RunPluginLocation::File(path) = &plugin_config.location {
        let retained = source_path(path)?;
        if &retained != path {
            return ScriptSource::installed(retained, direct_guard);
        }
    }

    let directories: Vec<_> = directories.into_iter().collect();
    let (path, source) = plugin_config.resolve_source_in(directories.iter().copied())?;
    let canonical = path
        .canonicalize()
        .context("resolve selected plugin entrypoint")?;
    if let Some(guard) = direct_guard
        && path == canonical
        && matches!(&plugin_config.location, RunPluginLocation::File(declared) if declared == &path)
    {
        return Ok(ScriptSource {
            path,
            source: source.into(),
            guard: Some(guard),
        });
    }

    // A relative URL can land in a different installation, including via
    // a directory symlink. Discovery bytes cannot cross a publication.
    #[cfg(test)]
    BEFORE_SOURCE_LOCK.with(|hook| {
        if let Some(before) = hook.take() {
            before();
        }
    });
    // A symlinked user directory can spell plugins/builtins while pointing
    // at ordinary files. Only use that spelling for a retained generation.
    let lock = match source_read_guard(&canonical)? {
        None if path != canonical && source_path(&path)? != path => source_read_guard(&path)?,
        lock => lock,
    };
    let Some(lock) = lock else {
        return Ok(ScriptSource {
            path: canonical,
            source: source.into(),
            guard: None,
        });
    };
    drop(source);
    let guard = Some(Arc::new(lock));
    let recheck = || -> Result<()> {
        anyhow::ensure!(
            path.canonicalize()
                .context("recheck installed plugin entrypoint")?
                == canonical,
            "installed plugin selection changed during lookup"
        );
        Ok(())
    };
    recheck()?;
    let retained = source_path(&path)?;
    if retained != path {
        return ScriptSource::installed(retained, guard);
    }
    if path != canonical {
        let retained = source_path(&canonical)?;
        if retained != canonical {
            // The alias resolves to the installed file for permissions, reload and
            // diagnostics. Steel maps that path to this same snapshot for imports.
            return Ok(ScriptSource {
                path: canonical,
                ..ScriptSource::installed(retained, guard)?
            });
        }
    }
    let (checked, source) = plugin_config.resolve_source_in(directories)?;
    anyhow::ensure!(
        checked == path,
        "installed plugin selection changed during lookup"
    );
    recheck()?;
    Ok(ScriptSource {
        path: canonical,
        source: source.into(),
        guard,
    })
}

/// What a pane declaration amounts to, in the words of the errors below.
fn describe_pane(declared: bool) -> &'static str {
    if declared {
        "a pane"
    } else {
        "no pane"
    }
}

/// The load error for a module whose evaluated declaration differs from the scan of its source.
pub(crate) fn pane_declaration_mismatch(scanned: bool, evaluated: bool) -> String {
    format!(
        "(yinz-declare-pane) must appear literally at the top level of the entry file (found {}, \
         evaluated {})",
        describe_pane(scanned),
        describe_pane(evaluated)
    )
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

pub struct PluginLoader {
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
    prefetched_source: Option<ScriptSource>,
    /// The pane declaration the prepare step scanned in `prefetched_source`.
    prefetched_declaration: Option<bool>,
    pick_request: Option<yinz_types::pick::PickRequest>,
    pick_cancelled: Option<Arc<AtomicBool>>,
    pick_opening: Option<Arc<AtomicBool>>,
    plugin_id: PluginId,
    load_id: Option<u64>,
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
            panes: loading_context.panes,
            prefetched_source: loading_context.prefetched_source,
            prefetched_declaration: loading_context.prefetched_declaration,
            pick_request: loading_context.pick_request,
            pick_cancelled: loading_context.pick_cancelled,
            pick_opening: loading_context.pick_opening,
            plugin_id: loading_context.plugin_id,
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

    pub fn start_plugin(&mut self) -> Result<()> {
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
        let err_context = || script_start_error(&self.plugin_config);
        self.loading_indication.override_previous_error();
        // A load, and the instances it clones for the other clients, evaluate the source its
        // declaration was scanned from. An instance for a client attaching to a running plugin
        // reads the entry again, as it always has, so that it runs what is on disk.
        let ScriptSource {
            path,
            source,
            guard,
        } = match &self.prefetched_source {
            Some(selected) => selected.clone(),
            None => {
                let selected = script_source(
                    &self.plugin_config,
                    [
                        self.user_plugin_dir.as_deref(),
                        self.site_plugin_dir.as_deref(),
                    ]
                    .into_iter()
                    .flatten(),
                    &self.yinz_data_dir,
                )?;
                self.check_declaration_unchanged(&selected.source)
                    .with_context(err_context)?;
                selected
            },
        };

        let mut plugin_env = self.create_plugin_env();
        plugin_env.resolved_source_path = Some(path.clone());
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
                crate::steel::spec(source.clone(), &path),
                plugin_env,
                client_cancel,
            ) {
                Ok(process) => process,
                Err(_) if self.script_client_disconnected() => {
                    return self.clone_instance_for_other_clients();
                },
                Err(error) => return Err(error).with_context(err_context),
            };
            #[cfg(test)]
            process
                .probe
                .record(crate::plugin_process::describe_observation::Event::Initialized);
            if let Err(error) = self.check_pane_declaration(&mut process) {
                process.dispose_with_cleanup(false);
                return Err(error).with_context(err_context);
            }
            let workers_started = (|| -> Result<()> {
                if process.env().surface != Surface::Headless {
                    process.env().require_capability("render")?;
                }
                let names = process.worker_names()?;
                if !names.is_empty() {
                    process.env().require_capability("workers")?;
                }
                let mut seen = std::collections::HashSet::new();
                for name in names {
                    if !seen.insert(name.clone()) {
                        continue;
                    }
                    if let Some(workers) = &process.env().workers {
                        workers.spawn(
                            name,
                            crate::steel::spec(source.clone(), &path),
                            self.worker_env(process.env()),
                            guard.clone(),
                        )?;
                    }
                }
                Ok(())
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
            if !load_is_current || self.script_client_disconnected() {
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
                return self.clone_instance_for_other_clients();
            }
            if let Some((version, configuration)) =
                plugin_map.client_configurations.get(&self.client_id)
            {
                // Older updates must not overwrite the bridge defaults captured by a newer context.
                if *version > self.configuration_version {
                    configuration.apply_to(&mut plugin.lock().unwrap());
                }
            }
            plugin_map.insert(
                self.plugin_id,
                self.client_id,
                plugin.clone(),
                subscriptions,
            )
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
            self.plugin_map
                .lock()
                .unwrap()
                .remove_matching_instance(self.plugin_id, &plugin);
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
    fn check_declaration_unchanged(&self, source: &str) -> Result<()> {
        let Some(loaded) = self.panes.lock().unwrap().scanned(self.plugin_id) else {
            return Ok(());
        };
        let Some(declaration) = yinz_steel::manifest::readable_pane_declaration(source)
            .context("reading the plugin's pane declaration")?
        else {
            return Ok(());
        };
        let declared =
            declaration.applies(self.plugin_config.initial_userspace_configuration.inner());
        if declared != loaded {
            bail!("{}", pane_declaration_changed(loaded, declared));
        }
        Ok(())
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
        process: &mut super::plugin_process::PluginProcess,
    ) -> Result<()> {
        let scanned = self
            .prefetched_declaration
            .or_else(|| self.panes.lock().unwrap().scanned(self.plugin_id));
        let Some(scanned) = scanned else {
            return Ok(());
        };
        let evaluated =
            process.pane_declared(self.plugin_config.initial_userspace_configuration.inner())?;
        #[cfg(test)]
        process.probe.record(
            crate::plugin_process::describe_observation::Event::Comparing(scanned, evaluated),
        );
        if evaluated != scanned {
            bail!("{}", pane_declaration_mismatch(scanned, evaluated));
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
        PluginEnv {
            worker_image: self.worker_image.clone(),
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
            generation: None,
            session_preparations: Default::default(),
            workers: None,
            client_id: self.client_id,
            owner_client_id: self.client_id,
            plugin_config: self.plugin_config.clone(),
            data_owner: self.data_owner.clone(),
            permissions: Arc::new(Mutex::new(None)),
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
                    log::error!(
                        "plugin {} load {:?} peer client {client_id} failed: {error:#}",
                        self.plugin_id,
                        self.load_id,
                    );
                    peer_failure.get_or_insert(error);
                }
            }
            if let Some(error) = peer_failure {
                // Like a failed later attachment, a failed peer must not fail surviving
                // instances. The outer load/reload completion replays cached work once,
                // after all peers have been attempted. A deferred primary is still live:
                // its generation-scoped completion/failure and deadline remain authoritative.
                let map = self.plugin_map.lock().unwrap();
                let survives = map.load_is_current(self.plugin_id, &self.cancel)
                    && map.has_available_instance(self.plugin_id)
                    && (!self.web.is_target(self.plugin_id)
                        || self.web.selected(self.plugin_id).is_some());
                if !survives {
                    return Err(error)
                        .context("no available primary or peer survived initialization");
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "unit/plugin_loader.rs"]
mod tests;
