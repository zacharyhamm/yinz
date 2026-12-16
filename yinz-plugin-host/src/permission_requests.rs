use super::*;
use crate::plugin_map::PermissionInstance;
use crate::plugin_process::EventAdmission;

#[cfg(test)]
thread_local! {
    /// A test's permission cache, read and written in place of the user's own when a request
    /// starts. Per thread, so a test never changes the cache seen by tests running beside it.
    pub(crate) static TEST_PERMISSION_CACHE: std::cell::RefCell<Option<PathBuf>> =
        const { std::cell::RefCell::new(None) };
}

impl crate::plugin_bridge::PluginBridge {
    /// `explicit`, or the session's permissions cache when it is `None`.
    pub(crate) fn permission_cache_path(&self, explicit: Option<PathBuf>) -> Result<PathBuf> {
        match explicit {
            Some(path) => Ok(path),
            None => Ok(self
                .senders
                .context()?
                .paths
                .permissions_cache()
                .to_path_buf()),
        }
    }
}

/// The cache a new request consults before it asks a person; `None` is the user's own.
fn request_permission_cache_path() -> Option<PathBuf> {
    #[cfg(test)]
    {
        if let Some(path) = TEST_PERMISSION_CACHE.with(|path| path.borrow().clone()) {
            return Some(path);
        }
    }
    None
}

pub(super) struct PendingPermission {
    identity: RunPlugin,
    cache_key: String,
    pub permissions: Vec<PermissionType>,
    recipients: HashSet<(PluginId, PluginInstanceId, ClientId)>,
    /// An answer was already decided, by a person or the permission cache, and its delivery
    /// waits for initialization to finish. Such a request no longer needs anyone.
    decided: bool,
}

impl PendingPermission {
    pub(super) fn plugin_ids(&self) -> impl Iterator<Item = PluginId> + '_ {
        self.recipients.iter().map(|(id, _, _)| *id)
    }

    pub(super) fn contains_plugin(&self, plugin: PluginId) -> bool {
        self.recipients.iter().any(|(id, _, _)| *id == plugin)
    }

    pub(super) fn is_decided(&self) -> bool {
        self.decided
    }
}

impl PluginBridge {
    /// Snapshot recipients without a guest lock; WebHost revalidates the load and live
    /// selected parent under its state lock. Decided but undelivered answers still count.
    pub(crate) fn reconcile_web_permissions(&self) {
        let Some(id) = self.web.target() else { return };
        let Some(load) = self.load_ids.get(&id).copied() else {
            return;
        };
        let generations = {
            let map = self.plugin_map.lock().unwrap();
            self.permission_requests
                .values()
                .flat_map(|pending| &pending.recipients)
                .filter(|(plugin, _, _)| *plugin == id)
                .filter_map(|(_, instance, _)| {
                    map.permission_instance(id, *instance)?
                        .workers
                        .map(|workers| workers.parent_generation)
                })
                .collect::<HashSet<_>>()
        };
        self.web.permissions_pending(id, load, &generations);
    }

    pub(crate) fn request_permissions(
        &mut self,
        plugin_id: PluginId,
        instance_id: PluginInstanceId,
        client_id: ClientId,
        permissions: Vec<PermissionType>,
        shutdown: Sender<()>,
    ) -> Result<()> {
        let Some(instance) = self
            .plugin_map
            .lock()
            .unwrap()
            .permission_instance(plugin_id, instance_id)
        else {
            return Ok(());
        };
        if instance.host.fixed_grants {
            return Ok(());
        }
        let run = self
            .run_plugin_of_plugin_id(plugin_id)
            .context("permission request plugin disappeared")?;
        let run = self.loaded_plugin_identity(plugin_id, run);
        let cache_key = instance
            .host
            .manifest_key
            .unwrap_or_else(|| run.location.to_string());
        if let Some(pending) = self.permission_requests.values_mut().find(|pending| {
            pending.cache_key == cache_key
                && pending.identity.location == run.location
                && pending.identity.configuration.without_caller_context()
                    == run.configuration.without_caller_context()
                && pending.permissions.iter().copied().collect::<HashSet<_>>()
                    == permissions.iter().copied().collect()
        }) {
            pending
                .recipients
                .insert((plugin_id, instance_id, client_id));
            self.plugin_callers.remove(&plugin_id);
            self.cache_plugin_events(plugin_id);
            self.reconcile_web_permissions();
            return Ok(());
        }
        self.next_permission_request += 1;
        let request_id = self.next_permission_request;
        self.permission_requests.insert(
            request_id,
            PendingPermission {
                identity: run.clone(),
                cache_key: cache_key.clone(),
                permissions: permissions.clone(),
                recipients: HashSet::from([(plugin_id, instance_id, client_id)]),
                decided: false,
            },
        );
        self.reconcile_web_permissions();
        self.cache_plugin_events(plugin_id);
        let caller = self.plugin_callers.remove(&plugin_id);
        let cache_path = request_permission_cache_path();
        if PermissionCache::from_path(self.permission_cache_path(cache_path.clone())?)
            .check_permissions(cache_key, &permissions)
        {
            return self.answer_permissions(
                request_id,
                PermissionStatus::Granted,
                cache_path,
                shutdown,
            );
        }
        let mut prompt =
            yinz_types::data::PluginPermission::new(run.location.to_string(), permissions);
        prompt.request_id = request_id;
        prompt.client_id = Some(client_id);
        prompt.caller = caller;
        self.senders
            .send_to_screen(ScreenInstruction::RequestPluginPermissions(
                plugin_id, prompt,
            ))
            .context("show permission modal")
    }

    pub(crate) fn cancel_permission_requests(
        &mut self,
        plugin: PluginId,
        instance: Option<PluginInstanceId>,
    ) {
        let mut cancelled = vec![];
        self.permission_requests.retain(|token, pending| {
            pending.recipients.retain(|(id, current, _)| {
                *id != plugin || instance.is_some_and(|instance| instance != *current)
            });
            if pending.recipients.is_empty() {
                cancelled.push(*token);
                false
            } else {
                true
            }
        });
        self.reconcile_web_permissions();
        for token in cancelled {
            self.senders
                .send_to_screen(ScreenInstruction::CancelPluginPermission(token))
                .non_fatal();
        }
        if !self
            .permission_requests
            .values()
            .any(|pending| pending.contains_plugin(plugin))
            && self
                .plugin_ids_waiting_for_permission_request
                .remove(&plugin)
            && let Some(load_id) = self.load_ids.get(&plugin).copied()
        {
            self.senders
                .send_to_plugin(PluginInstruction::ApplyCachedEvents {
                    load_id,
                    plugin_ids: vec![plugin],
                    done_receiving_permissions: true,
                })
                .context("replay events after permission cancellation")
                .non_fatal();
        }
    }

    pub(crate) fn answer_permissions(
        &mut self,
        token: u64,
        status: PermissionStatus,
        cache_path: Option<PathBuf>,
        shutdown: Sender<()>,
    ) -> Result<()> {
        let initializing = self.permission_requests.get(&token).and_then(|pending| {
            self.loading_plugins
                .iter()
                .find_map(|(id, _)| pending.contains_plugin(*id).then_some(*id))
        });
        if let Some(plugin) = initializing {
            // Let every initializing client join the request before consuming its answer.
            let cache_path = cache_path.clone();
            if self.plugin_executor.execute_for_plugin_tagged(
                plugin,
                "permission answer",
                false,
                move |senders, _, _| {
                    senders
                        .send_to_plugin(PluginInstruction::PermissionAnswer {
                            request_id: token,
                            status,
                            cache_path,
                        })
                        .context("defer permission answer until initialization finishes")
                        .non_fatal();
                },
            ) {
                if let Some(pending) = self.permission_requests.get_mut(&token) {
                    pending.decided = true;
                }
                return Ok(());
            }
        }
        let Some(pending) = self.permission_requests.remove(&token) else {
            return Ok(());
        };
        self.senders
            .send_to_screen(ScreenInstruction::CancelPluginPermission(token))
            .non_fatal();
        let plugins: HashSet<_> = pending.recipients.iter().map(|(id, _, _)| *id).collect();
        let mut answered = HashSet::new();
        let mut granted = false;
        for (plugin_id, instance_id, client) in pending.recipients {
            let target = self
                .plugin_map
                .lock()
                .unwrap()
                .permission_instance(plugin_id, instance_id);
            let Some(PermissionInstance {
                owner,
                runtime,
                host,
                workers,
            }) = target
            else {
                continue;
            };
            if host.fixed_grants {
                continue;
            }
            // Never the instance's guest lock: a guest call holds it for as long as it runs, and
            // only this thread can deliver the cancellation that stops one. The permission set
            // and the worker coordinator are shared with the runtime and change here at once,
            // ahead of the callbacks queued below.
            if answered.insert((plugin_id, instance_id)) {
                if status == PermissionStatus::Denied
                    && let Some(workers) = &workers
                    && let Some(load) = self.load_ids.get(&plugin_id)
                {
                    self.web
                        .permission_denied(plugin_id, *load, workers.parent_generation);
                }

                // Denial answers the FIFO head, preserving all earlier grants.
                let mut permissions = host.permissions().unwrap_or_default();
                if status == PermissionStatus::Granted {
                    if !granted {
                        // Save before callbacks can issue synchronous queries to this thread.
                        let mut cache = PermissionCache::from_path(
                            self.permission_cache_path(cache_path.clone())?,
                        );
                        cache.grant(pending.cache_key.clone(), pending.permissions.clone());
                        cache
                            .write_to_file()
                            .context("save plugin permission grant")
                            .non_fatal();
                        granted = true;
                    }
                    permissions.extend(pending.permissions.iter().copied());
                }
                host.set_permissions(permissions);
                if let Some(workers) = &workers {
                    workers.permission_answer(
                        &self.senders,
                        plugin_id,
                        owner,
                        &pending.permissions,
                        status,
                    );
                }
            }
            let shared = host.shared;
            let shutdown = shutdown.clone();
            self.plugin_executor.execute_for_plugin_tagged(
                plugin_id,
                "permissions",
                false,
                move |senders, _, clients| {
                    let _shutdown = shutdown;
                    let clients = if shared {
                        clients.lock().unwrap().clone()
                    } else {
                        vec![owner]
                    };
                    let mut runtime = runtime.lock().unwrap();
                    if runtime.is_unavailable() {
                        return;
                    }
                    let generation = runtime.generation();
                    let subscriptions = runtime.env().subscriptions.lock().unwrap().clone();
                    if generation.is_none()
                        && !subscriptions.contains(&EventType::PermissionRequestResult)
                    {
                        return;
                    }
                    let mut assets = vec![];
                    let result = apply_events_to_plugin(
                        plugin_id,
                        &clients,
                        &mut runtime,
                        &[(
                            client,
                            Event::PermissionRequestResult(status),
                            EventAdmission::Standard,
                        )],
                        &mut assets,
                        senders.clone(),
                    );
                    drop(runtime);
                    match result {
                        Ok(()) if !assets.is_empty() => senders
                            .send_to_screen(ScreenInstruction::PluginBytes(assets))
                            .context("render plugin permission result")
                            .non_fatal(),
                        Ok(()) => {},
                        Err(error) => handle_plugin_crash(
                            plugin_id,
                            generation,
                            Some(instance_id),
                            format!("{error:#}"),
                            senders,
                        ),
                    }
                },
            );
        }
        self.reconcile_web_permissions();
        let ready = plugins
            .into_iter()
            .filter(|plugin| {
                !self
                    .permission_requests
                    .values()
                    .any(|pending| pending.contains_plugin(*plugin))
            })
            .collect();
        self.apply_cached_events(ready, true, shutdown)?;
        Ok(())
    }
}
