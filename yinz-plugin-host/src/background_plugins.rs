//! Session lifecycle operations reuse the loader and its retained retry metadata.
use super::*;
use std::collections::BTreeSet;
use yinz_types::cli::{PluginOperation, PluginRequest, PluginResponse, PluginState, PluginStatus};
use yinz_types::input::hooks::Hooks;

// A single diagnostic can exceed the entire IPC frame. Leave room for other
// statuses even when JSON escaping costs six bytes per input byte.
const MAX_STATUS_ERROR_BYTES: usize = 8 * 1024;

/// Each bound hook point's alias or location. The configuration can hold secrets, so only the
/// name is copied.
pub(crate) fn hook_bindings(hooks: &Hooks) -> BTreeMap<String, String> {
    hooks
        .inner()
        .iter()
        .map(|(point, plugin)| (point.as_str().to_owned(), plugin.location_string()))
        .collect()
}

fn status_identity(value: &str) -> String {
    const LIMIT: usize = 256;
    const ELISION: &str = " … [elided] … ";
    if value.len() <= LIMIT {
        return value.to_owned();
    }
    let half = (LIMIT - ELISION.len()) / 2;
    let head = value.floor_char_boundary(half);
    let tail = value.ceil_char_boundary(value.len() - half);
    format!("{}{ELISION}{}", &value[..head], &value[tail..])
}

// Reserve the entire shell argument before adding the redundant source display.
// Generic status clipping would otherwise elide the middle of a valid URL.
pub(super) fn build_diagnostic(path: &std::path::Path, target: &str, reason: &str) -> String {
    const LIMIT: usize = MAX_STATUS_ERROR_BYTES;
    const NOTE: &str = " (add --configuration-json if ambiguous)";
    let command = |arg: &str| format!("yinz plugins log '{}'", arg.replace('\'', "'\\''"));
    let mut hint = command(target);
    if hint.len() > LIMIT
        && let Some(raw) = path.to_str().filter(|s| !s.contains(char::is_control))
    {
        hint = command(raw);
    }
    if hint.len() > LIMIT {
        hint = "Run yinz plugins log with the absolute path to the attempted plugin.kdl".into();
    }
    let prefix = "Build failed: ";
    let separator = ". See ";
    let Some(budget) = LIMIT.checked_sub(prefix.len() + hint.len() + separator.len()) else {
        return hint;
    };
    let reason = &reason[..reason.floor_char_boundary(budget.min(2048).min(reason.len()))];
    let source = format!("Build {path:?} failed: ");
    let prefix = if source.len() - prefix.len() + reason.len() <= budget {
        &source
    } else {
        prefix
    };
    let mut diagnostic = format!("{prefix}{reason}{separator}{hint}");
    if diagnostic.len() + NOTE.len() <= LIMIT {
        diagnostic.push_str(NOTE);
    }
    diagnostic
}

fn status_error(error: &str, limit: usize) -> String {
    const ELISION: &str = " … [elided] … ";
    if error.len() <= limit {
        return error.to_owned();
    }

    // Keep the script path and stage, then the expected type after the value.
    // An optional anyhow backtrace follows the cause in the stored debug text.
    let cause = error
        .rsplit_once("\n\nStack backtrace:")
        .map_or(error, |(cause, _)| cause);
    let budget = limit - ELISION.len();
    if cause.len() <= budget {
        return format!("{cause}{ELISION}");
    }
    let head = cause.floor_char_boundary(budget * 3 / 4);
    let tail = cause.ceil_char_boundary(cause.len() - (budget - head));
    format!("{}{ELISION}{}", &cause[..head], &cause[tail..])
}

/// The declaration is still needed for explicit start. Keep the selected identity
/// even after a stop, so an unchanged configuration cannot revive the plugin.
pub(super) struct ConfiguredPlugin {
    id: PluginId,
    pub(super) run: RunPlugin,
    location: RunPluginLocation,
}

impl ConfiguredPlugin {
    fn matches(&self, run: &RunPlugin, location: &RunPluginLocation) -> bool {
        self.location == *location
            && self.run.configuration.without_caller_context()
                == run.configuration.without_caller_context()
    }
}

impl PluginBridge {
    pub(crate) fn select_plugin(&self, run: &RunPlugin) -> Result<PluginConfig> {
        PluginConfig::select_in(
            run,
            [
                self.user_plugin_dir.as_deref(),
                self.site_plugin_dir.as_deref(),
            ]
            .into_iter()
            .flatten(),
        )
    }

    pub(super) fn normalize_plugin(&self, mut run: RunPlugin) -> RunPlugin {
        run.location = self.normalized_location(&run);
        run
    }

    fn normalized_location(&self, run: &RunPlugin) -> RunPluginLocation {
        if !matches!(run.location, RunPluginLocation::File(_)) {
            return run.location.clone();
        }
        self.select_plugin(run)
            .map_or_else(|_| run.location.clone(), |config| config.location)
    }

    pub(super) fn refresh_loaded_plugin_location(&mut self, id: PluginId) {
        let map = self.plugin_map.lock().unwrap();
        // Failed loads retain metadata, but must not move the declaration's mapping.
        if map.get_running_plugin(id, None).is_none() {
            return;
        }
        if let Some(metadata) = map.cached_metadata(id)
            && let (RunPluginLocation::File(_), Some(source)) =
                (&metadata.config.location, &metadata.resolved_source_path)
        {
            for configured in self
                .configured_plugins
                .iter_mut()
                .filter(|entry| entry.id == id)
            {
                configured.location = if metadata.config.manifest.is_some() {
                    metadata.config.location.clone()
                } else {
                    RunPluginLocation::File(source.clone())
                };
            }
        }
    }

    fn identities(&self) -> BTreeMap<PluginId, RunPlugin> {
        let mut plugins = self.plugin_map.lock().unwrap().list_plugins();
        plugins.extend(self.loading_plugins.iter().cloned());
        plugins
    }

    pub(super) fn loaded_plugin_identity(&self, id: PluginId, run: RunPlugin) -> RunPlugin {
        if matches!(run.location, RunPluginLocation::File(_))
            && let Some(path) = self
                .plugin_map
                .lock()
                .unwrap()
                // Identity is fixed at load; the guest may be waiting for this thread's reply.
                .cached_metadata(id)
                .and_then(|metadata| {
                    metadata
                        .config
                        .manifest
                        .as_ref()
                        .map(|manifest| manifest.identity())
                        .or_else(|| metadata.resolved_source_path.clone())
                })
        {
            // This belongs to this load, even if its declaration's symlink has moved.
            return RunPlugin {
                location: RunPluginLocation::File(path),
                ..run
            };
        }
        self.normalize_plugin(run)
    }

    // Only fall back to source matching when neither side is a local manifest.
    fn matches_manifest(&self, id: PluginId, target_key: Option<&str>) -> Option<bool> {
        let loaded_key = self
            .plugin_config_of_plugin_id(id)
            .and_then(|config| config.local_manifest_key());
        (loaded_key.is_some() || target_key.is_some())
            .then_some(loaded_key.as_deref() == target_key)
    }

    fn matches_location(&self, id: PluginId, run: &RunPlugin, target: &RunPlugin) -> bool {
        let target_key = self
            .select_plugin(target)
            .ok()
            .and_then(|config| config.local_manifest_key());
        if let Some(matches) = self.matches_manifest(id, target_key.as_deref()) {
            return matches;
        }
        let declaration = |run: &RunPlugin| match &run.location {
            RunPluginLocation::File(path) => Some(
                self.yinz_cwd.join(
                    run.declared_path
                        .as_ref()
                        .filter(|path| !path.as_os_str().is_empty())
                        .unwrap_or(path),
                ),
            ),
            _ => None,
        };
        run.location == target.location
            || declaration(run).is_some_and(|path| Some(path) == declaration(target))
            || self.loaded_plugin_identity(id, run.clone()).location
                == self.normalize_plugin(target.clone()).location
    }

    pub(super) fn same_identity(&self, left: &RunPlugin, right: &RunPlugin) -> bool {
        self.normalize_plugin(left.clone()).location
            == self.normalize_plugin(right.clone()).location
            && left.configuration.without_caller_context()
                == right.configuration.without_caller_context()
    }

    pub(crate) fn cancel_web_load(&self, id: PluginId) {
        if let Some(cancel) = self.cancel_tokens.get(&id) {
            cancel.store(true, Ordering::Release);
        }
    }

    pub(super) fn reserve_configured_web(
        &mut self,
        id: PluginId,
        run: &RunPlugin,
        selected: Option<&PluginConfig>,
    ) {
        if let Some(target) = self.web.configured()
            && run.configuration.without_caller_context()
                == target.configuration.without_caller_context()
            // A fresh load has no cached metadata until preparation.
            && match selected.and_then(PluginConfig::local_manifest_key) {
                Some(key) => self.select_plugin(&target).ok().and_then(|config| config.local_manifest_key()) == Some(key),
                None => self.matches_location(id, run, &target),
            }
        {
            self.web.reserve(id);
            if self.web.is_target(id) {
                self.independent_plugin_ids.insert(id);
            }
        }
    }

    pub(crate) fn start_background_plugin(
        &mut self,
        declaration: RunPluginOrAlias,
        client: ClientId,
        independent: bool,
    ) -> Result<(PluginId, ClientId)> {
        self.start_background_plugin_then(declaration, client, independent, |_| {})
    }

    /// [`Self::start_background_plugin`], calling `before_load` with the plugin's id before a new
    /// instance is queued, so the caller can record that id before guest initialization runs on
    /// the executor. An instance already running is announced as well. When the load is refused
    /// before an instance exists, the announced id is never used.
    pub(crate) fn start_background_plugin_then(
        &mut self,
        mut declaration: RunPluginOrAlias,
        client: ClientId,
        independent: bool,
        before_load: impl FnOnce(PluginId),
    ) -> Result<(PluginId, ClientId)> {
        {
            let aliases = self.plugin_aliases.lock().unwrap();
            yinz_runtime::plugin_location::validate_binding(&declaration, &aliases)?;
            declaration.populate_run_plugin_if_needed(&aliases);
        }
        let run = declaration
            .get_run_plugin()
            .context("unknown plugin alias")?;
        let selected = self
            .select_plugin(&run)
            .with_context(|| format!("Failed to resolve plugin: {}", run.location))?;
        // A declaration can select a different script after a search root changes.
        // Configuration adds that source even when the old one is still wanted.
        let configured_location = (!independent).then(|| {
            (
                self.normalized_location(&run),
                selected.local_manifest_key(),
            )
        });
        let existing = self.identities().into_iter().find(|(id, other)| {
            other.configuration.without_caller_context()
                == run.configuration.without_caller_context()
                && match &configured_location {
                    Some((location, key)) => self
                        .matches_manifest(*id, key.as_deref())
                        .unwrap_or_else(|| {
                            self.loaded_plugin_identity(*id, other.clone()).location == *location
                        }),
                    None => self.matches_location(*id, other, &run),
                }
        });
        let (id, owner) = if let Some((id, _)) = existing {
            self.reserve_configured_web(id, &run, None);
            before_load(id);
            (id, self.get_first_client_id().unwrap_or(client))
        } else {
            // `load_plugin` takes this id before it queues guest initialization.
            let announced = self.next_plugin_id();
            before_load(announced);
            // A background start: a plugin that declares a pane gets a parked record, which the
            // ledger records before the executor can enter guest initialization.
            let (id, owner) = self.load_plugin(
                &Some(run.clone()),
                None,
                Size::default(),
                run.initial_cwd.clone(),
                false,
                Some(client),
                PaneRequest::Parked {
                    run: RunPluginOrAlias::RunPlugin(run.clone()),
                    cwd: run.initial_cwd.clone(),
                    client_id: client,
                },
            )?;
            debug_assert_eq!(id, announced, "load_plugin used another plugin id");
            if !independent && !self.web.is_target(id) {
                self.independent_plugin_ids.remove(&id);
            }
            (id, owner)
        };
        if independent {
            self.independent_plugin_ids.insert(id);
        }
        Ok((id, owner))
    }

    pub(crate) fn reconcile_background_plugins(
        &mut self,
        declarations: BTreeSet<RunPluginOrAlias>,
        client: ClientId,
    ) -> Result<()> {
        let aliases = self.plugin_aliases.lock().unwrap().clone();
        let desired: Vec<_> = declarations
            .into_iter()
            .filter_map(|mut declaration| {
                if let Err(error) =
                    yinz_runtime::plugin_location::validate_binding(&declaration, &aliases)
                {
                    log::error!("Cannot load background plugin: {error}");
                    return None;
                }
                declaration.populate_run_plugin_if_needed(&aliases);
                match declaration.get_run_plugin() {
                    Some(run) => {
                        // Only the incoming set uses the new search roots.
                        let location = self.normalized_location(&run);
                        Some((run, location))
                    },
                    None => {
                        log::error!("Unknown background plugin alias: {declaration:?}");
                        None
                    },
                }
            })
            .collect();
        let removed: BTreeSet<_> = self
            .configured_plugins
            .iter()
            .filter(|old| {
                !self.independent_plugin_ids.contains(&old.id)
                    && self.load_ids.contains_key(&old.id)
                    && !desired
                        .iter()
                        .any(|(run, location)| old.matches(run, location))
            })
            .map(|old| old.id)
            .collect();
        for id in removed {
            self.stop_plugin(id)?;
        }
        let mut reconciled: Vec<ConfiguredPlugin> = vec![];
        let mut retained = HashSet::new();
        for (run, location) in desired {
            // Reloading a symlink can bring several IDs to the same source.
            // Keep each ID reachable for removal, even with one declaration.
            let previous_len = reconciled.len();
            for old in &self.configured_plugins {
                if old.matches(&run, &location) && retained.insert(old.id) {
                    reconciled.push(ConfiguredPlugin {
                        id: old.id,
                        run: run.clone(),
                        location: location.clone(),
                    });
                }
            }
            if reconciled.len() != previous_len {
                continue;
            }
            let id = if let Some(old) = reconciled.iter().find(|old| old.matches(&run, &location)) {
                old.id
            } else {
                match self.start_background_plugin(
                    RunPluginOrAlias::RunPlugin(run.clone()),
                    client,
                    false,
                ) {
                    Ok((id, _)) => id,
                    Err(error) => {
                        log::error!("Failed to start background plugin {run:?}: {error:#}");
                        continue;
                    },
                }
            };
            reconciled.push(ConfiguredPlugin { id, run, location });
        }
        self.configured_plugins = reconciled;
        Ok(())
    }

    fn stop_plugin(&mut self, id: PluginId) -> Result<()> {
        self.unload_plugin(id)
    }

    /// The sorted event and permission names registered by the live copies of a plugin.
    /// Never waits for a guest lock, which a running plugin call can hold without limit.
    fn registrations(&self, id: PluginId, run: &RunPlugin) -> (Vec<String>, Option<Vec<String>>) {
        let copies = self.plugin_map.lock().unwrap().live_registrations(id);
        let mut subscriptions = BTreeSet::new();
        let mut permissions = BTreeSet::new();
        for (events, host) in copies {
            let events = events.lock().unwrap_or_else(PoisonError::into_inner);
            subscriptions.extend(events.iter().map(ToString::to_string));
            drop(events);
            permissions.extend(
                host.permissions()
                    .into_iter()
                    .flatten()
                    .map(|permission| permission.to_string()),
            );
        }
        let builtin = matches!(run.location, RunPluginLocation::Yinz(_));
        (
            subscriptions.into_iter().collect(),
            (!builtin).then(|| permissions.into_iter().collect()),
        )
    }

    fn plugin_status(&self, id: PluginId, run: &RunPlugin) -> PluginStatus {
        let (mut clients, runner_name, runner_version, protocol_version, build_has_survivor) = {
            let map = self.plugin_map.lock().unwrap();
            let runner = map.runner_identity(id);
            (
                map.owner_client_ids_of_plugin_id(id),
                runner.map(|(identity, _)| status_identity(&identity.name)),
                runner.map(|(identity, _)| status_identity(&identity.version)),
                runner.map(|(_, version)| *version),
                self.builds.errors.contains_key(&id) && map.has_available_instance(id),
            )
        };
        clients.sort();
        let latest_error = self.latest_plugin_errors.get(&id).map(|error| {
            if self.web.is_target(id) {
                self.web
                    .status()
                    .and_then(|s| {
                        s.failure.map(|f| {
                            format!(
                                "{}; target={:?} load={:?} generation={:?}",
                                f.summary(),
                                s.target,
                                s.load,
                                s.generation
                            )
                        })
                    })
                    .unwrap_or_else(|| "configured application initialization failed".into())
            } else if error.len() > MAX_STATUS_ERROR_BYTES
                && let Some(marker) = self.manifest_attempts.get(&id).and_then(|a| a.marker.get())
                && let Some(detail) = error.strip_prefix(marker).and_then(|s| s.strip_prefix(' '))
                && let Some(line) = detail.lines().next()
                && line.len() <= MAX_STATUS_ERROR_BYTES
                && (line.starts_with("Build ") || line.starts_with("yinz plugins log '"))
            {
                // The bounded build diagnostic already includes its complete lookup.
                // Keep the redundant source marker and backtrace in the log.
                line.to_owned()
            } else {
                status_error(error, MAX_STATUS_ERROR_BYTES)
            }
        });
        // Attachment errors are recoverable only while another instance serves.
        let state = if latest_error.is_some()
            || (self.builds.attach_errors.contains(&id) && !build_has_survivor)
        {
            PluginState::Failed
        } else if self.plugin_ids_waiting_for_permission_request.contains(&id) {
            PluginState::AwaitingPermission
        } else if clients.is_empty() || self.loading_plugins.iter().any(|(p, _)| *p == id) {
            PluginState::Loading
        } else {
            PluginState::Running
        };
        let (background, pane) = {
            let panes = self.panes.lock().unwrap();
            (panes.background(id), panes.presence(id))
        };
        let build_error = self.builds.errors.get(&id).map(|error| {
            if self.builds.reload_build_pending(id) {
                let progress = format!(
                    "Reload build pending. See yinz plugins log plugin_{id}. Previous error"
                );
                // Never clip a quoted lookup command in the historical diagnostic.
                return if progress.len() + 2 + error.len() <= MAX_STATUS_ERROR_BYTES {
                    format!("{progress}: {error}")
                } else {
                    format!("{progress} omitted.")
                };
            }
            error.clone()
        });
        // A crash can leave another copy serving. Keep the failure state above,
        // but reserve the complete attempted-source command before clipping the
        // crash summary. Full crash details remain in the live source's log.
        let latest_error = match (latest_error, build_error) {
            (Some(crash), Some(mut build))
                if build_has_survivor
                    && !self.builds.attach_errors.contains(&id)
                    && !self.web.is_target(id) =>
            {
                let label = format!("\nInstance failure (yinz plugins log plugin_{id}): ");
                if let Some(room) = MAX_STATUS_ERROR_BYTES.checked_sub(build.len() + label.len())
                    && room >= 64
                {
                    build.push_str(&label);
                    build.push_str(&status_error(&crash, room));
                }
                Some(build)
            },
            (error, build) => error.or(build),
        };
        let (subscriptions, permissions) = self.registrations(id, run);
        PluginStatus {
            runner_name,
            runner_version,
            protocol_version,
            id,
            location: match &self.loaded_plugin_identity(id, run.clone()).location {
                RunPluginLocation::File(path) => Url::from_file_path(path)
                    .map(String::from)
                    .unwrap_or_else(|_| path.display().to_string()),
                location => location.display(),
            },
            configuration: run.configuration.without_caller_context(),
            background,
            shared: self.plugin_is_shared(&id),
            clients,
            state,
            pending_permissions: self
                .permission_requests
                .values()
                .filter(|pending| pending.contains_plugin(id))
                .flat_map(|pending| pending.permissions.iter().copied())
                .collect(),
            latest_error,
            pane,
            commands: yinz_types::plugin_commands::commands_of(id),
            subscriptions,
            permissions,
        }
    }

    pub(crate) fn plugin_request(
        &mut self,
        request: PluginRequest,
        client: ClientId,
    ) -> Result<PluginResponse> {
        let existing = self.identities();
        if request.operation == PluginOperation::List {
            return Ok(PluginResponse {
                plugins: existing
                    .iter()
                    .map(|(id, run)| self.plugin_status(*id, run))
                    .collect(),
                ..Default::default()
            });
        }
        let target = request
            .target
            .as_deref()
            .context("plugin target is required")?;
        yinz_runtime::plugin_location::validate_selector(target)?;
        for run in request.candidates.iter().chain(request.fallback.iter()) {
            yinz_runtime::plugin_location::validate_run(run)?;
        }
        let by_id = target
            .strip_prefix("plugin_")
            .and_then(|id| id.parse::<u32>().ok())
            .map(PluginId::new);
        let mut fallback = request.fallback;
        // Inspect sends the declaration twice when JSON cannot carry the
        // canonical File. Recover that Scheme key before consulting the cache:
        // a plain path query may have pinned the link to an earlier source.
        if request.operation == PluginOperation::Inspect
            && by_id.is_none()
            && let Some(run) = &mut fallback
            && let RunPluginLocation::File(path) = &run.location
            && run.declared_path.as_ref() == Some(path)
            && let Ok(selected) = self.select_plugin(run)
            && selected.local_manifest().is_none()
            && let RunPluginLocation::File(native) = selected.location
            && native.to_str().is_none()
        {
            run.location = RunPluginLocation::File(native);
        }
        // Only the session knows the search roots. Probe plain relative paths
        // for manifests without adding a Scheme fallback or pinning the probe.
        let manifest = fallback
            .as_ref()
            .filter(|run| {
                request.operation == PluginOperation::Inspect
                    && by_id.is_none()
                    && (target.starts_with("./") || target.starts_with("../"))
                    && matches!(run.location, RunPluginLocation::File(_))
                    && run.declared_path.is_none()
                    && run.relative_path.is_none()
            })
            .and_then(|run| {
                let mut probe = run.clone();
                probe.relative_path = Some(target.into());
                self.select_plugin(&probe).ok()?.local_manifest_key()
            });
        if request.operation == PluginOperation::Reload
            && by_id.is_none()
            && let Some(target) = &fallback
        {
            self.check_build_target(target, request.configuration.as_ref())?;
        }
        let matches: Vec<_> = existing
            .iter()
            .filter(|(id, run)| {
                let location_matches = by_id.map(|wanted| **id == wanted).unwrap_or_else(|| {
                    if let Some(key) = manifest.as_deref() {
                        return self.matches_manifest(**id, Some(key)) == Some(true);
                    }
                    fallback
                        .as_ref()
                        .is_some_and(|fallback| self.matches_location(**id, run, fallback))
                });
                location_matches
                    && request.configuration.as_ref().is_none_or(|configuration| {
                        *configuration == run.configuration.without_caller_context()
                    })
            })
            .collect();
        let mut configurations: Vec<_> = matches
            .iter()
            .map(|(_, run)| run.configuration.without_caller_context())
            .collect();
        configurations.sort();
        configurations.dedup();
        if configurations.len() > 1 {
            let advice = if request.operation == PluginOperation::Inspect
                && fallback
                    .as_ref()
                    .is_some_and(|run| matches!(run.location, RunPluginLocation::Yinz(_)))
            {
                "use `plugins log plugin_N` with a matching instance ID in the same session \
                 (keep any `--session NAME` before `plugins`)"
            } else {
                "specify --configuration-json"
            };
            anyhow::bail!(
                "ambiguous plugin {target}; {advice}: {}",
                matches
                    .iter()
                    .map(|(id, run)| format!(
                        "plugin_{id} {}",
                        serde_json::to_string(run.configuration.inner()).unwrap_or_default()
                    ))
                    .collect::<Vec<_>>()
                    .join(", ")
            );
        }
        let run = if let Some((_, run)) = matches.first() {
            (*run).clone()
        } else {
            if request.operation != PluginOperation::Start {
                if request.operation == PluginOperation::Inspect {
                    return Ok(PluginResponse::default());
                }
                anyhow::bail!("{target} not loaded; use plugins start");
            }
            let mut fallback =
                fallback.context("cannot start a missing plugin ID; use a location")?;
            if let Some(configuration) = &request.configuration {
                fallback.configuration = PluginUserConfiguration::new(configuration.clone());
            } else {
                let mut candidates: Vec<_> = request
                    .candidates
                    .into_iter()
                    .chain(
                        self.configured_plugins
                            .iter()
                            .map(|entry| entry.run.clone()),
                    )
                    .filter(|run| {
                        self.normalize_plugin(run.clone()).location
                            == self.normalize_plugin(fallback.clone()).location
                    })
                    .collect();
                candidates.sort_by_key(|run| run.configuration.without_caller_context());
                candidates.dedup_by(|a, b| self.same_identity(a, b));
                if candidates.len() > 1 {
                    anyhow::bail!(
                        "ambiguous plugin {target}; specify --configuration-json: {}",
                        serde_json::to_string(
                            &candidates
                                .iter()
                                .map(|run| run.configuration.inner())
                                .collect::<Vec<_>>()
                        )
                        .context("encode configurations")?
                    );
                }
                if let Some(candidate) = candidates.pop() {
                    fallback = candidate;
                }
            }
            fallback
        };
        let ids: Vec<_> = matches.iter().map(|(id, _)| **id).collect();
        if request.operation == PluginOperation::Reload {
            for &id in &ids {
                self.check_build(id)?;
            }
        }
        let mut statuses = vec![];
        if request.operation == PluginOperation::Start {
            if let Some(target) = self.web.target()
                && self
                    .web
                    .configured()
                    .is_some_and(|configured| self.same_identity(&configured, &run))
                && self
                    .web
                    .status()
                    .is_some_and(|s| matches!(s.phase, yinz_types::web::ApplicationPhase::Stopped))
            {
                self.web.reset(target);
                self.web.set_target(None);
            }
            let (id, _) = self.start_background_plugin(
                RunPluginOrAlias::RunPlugin(run.clone()),
                client,
                true,
            )?;
            if let Some(caller) = request.caller {
                self.plugin_callers.insert(id, caller);
            }
            statuses.push(self.plugin_status(id, &run));
        } else {
            for id in ids {
                match request.operation {
                    PluginOperation::Reload => {
                        if self.loading_plugins.iter().any(|(p, _)| *p == id) {
                            if let Some(caller) = request.caller {
                                self.plugin_callers.insert(id, caller);
                            }
                            self.pending_plugin_id_reloads.insert(id);
                        } else {
                            self.reload_for_caller(id, request.caller)?;
                        }
                    },
                    PluginOperation::Stop => {
                        let mut status = self.plugin_status(id, &run);
                        self.stop_plugin(id)?;
                        status.state = PluginState::Stopped;
                        status.clients.clear();
                        status.pending_permissions.clear();
                        status.subscriptions.clear();
                        if let Some(permissions) = &mut status.permissions {
                            permissions.clear();
                        }
                        statuses.push(status);
                        continue;
                    },
                    _ => {},
                }
                statuses.push(self.plugin_status(id, &run));
            }
        }
        Ok(PluginResponse {
            plugins: statuses,
            ..Default::default()
        })
    }
}
