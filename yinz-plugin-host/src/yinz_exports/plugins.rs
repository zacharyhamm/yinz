//! Plugin lifecycle, messaging, metadata, and configuration commands.

use super::permissions::has_permission;
use crate::plugin_bridge::handle_plugin_crash;
use crate::plugin_map::PluginEnv;
use crate::plugin_panes::Surface;
use crate::{LoadPluginRequest, PaneId, PluginInstruction};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process;
use std::time::Duration;
use yinz_bus::screen::ScreenInstruction;
use yinz_bus::thread_bus::ThreadSenders;
use yinz_bus::ServerInstruction;
use yinz_plugin_protocol::TypedReply;
use yinz_runtime::consts::VERSION;
use yinz_runtime::errors::prelude::*;
use yinz_runtime::home::absolute_lexical;
use yinz_session::sessions::generate_random_name as generate_random_name_impl;
use yinz_types::data::{
    Event, EventType, InputLayer, InputMode, MessageToPlugin, PermissionType, PluginIds,
    PluginMessage,
};
use yinz_types::input::actions::Action;
use yinz_types::input::keybinds::Keybinds;
use yinz_types::input::options::Options;
use yinz_types::internal_ids::{PluginId, ProcessId};
use yinz_types::keys::KeyWithModifier;
use yinz_types::units::SignedUnixMillis;

pub(crate) fn broadcast_project_providers(senders: &ThreadSenders) {
    crate::project_provider::invalidate();
    senders
        .send_to_screen(ScreenInstruction::InvalidateAgentEventProjects)
        .context("invalidate project memberships")
        .non_fatal();
    senders
        .send_to_plugin(PluginInstruction::Update(vec![(
            None,
            None,
            Event::ProjectProvidersChanged(yinz_types::project_provider::providers()),
        )]))
        .context("broadcast project providers")
        .non_fatal();
}

pub(crate) fn broadcast_agent_providers(senders: &ThreadSenders) {
    senders
        .send_to_plugin(PluginInstruction::Update(vec![(
            None,
            None,
            Event::AgentProvidersChanged(yinz_types::agent::provider::providers()),
        )]))
        .context("broadcast agent providers")
        .non_fatal();
}

pub(super) fn subscribe(env: &PluginEnv, event_list: HashSet<EventType>) -> Result<()> {
    if event_list.contains(&EventType::StatusSegments) {
        env.subscribe_status()
            .context("subscribe to status segments")?;
    }
    let wants_timezones = event_list.contains(&EventType::ClientTimezoneChanged);
    let background_subscriptions = {
        let mut subscriptions = env.subscriptions.lock().to_anyhow()?;
        subscriptions.extend(event_list.clone());
        env.routes_events_by_registry()
            .then(|| subscriptions.clone())
    };
    env.senders
        .send_to_plugin(PluginInstruction::PluginSubscribedToEvents(
            env.plugin_id,
            env.client_id,
            event_list,
            // The plugin thread must not lock this guest to inspect its metadata:
            // the guest may already be waiting for a synchronous reply from it.
            background_subscriptions,
            env.instance_id,
            env.detached_callback_owner == Some(env.client_id),
        ))
        .context("register plugin subscriptions")?;
    if wants_timezones {
        env.senders
            .send_to_screen(ScreenInstruction::ReportClientTimezones {
                plugin_id: env.plugin_id,
                client_id: env.client_id,
                instance: env.instance_id,
                generation: env.generation,
            })
            .context("request timezone subscription snapshot")?;
    }
    Ok(())
}

pub(super) fn unblock_cli_pipe_input(env: &PluginEnv, pipe_name: String) {
    env.input_pipes_to_unblock.lock().unwrap().insert(pipe_name);
}

pub(super) fn block_cli_pipe_input(env: &PluginEnv, pipe_name: String) {
    env.input_pipes_to_block.lock().unwrap().insert(pipe_name);
}

pub(super) fn cli_pipe_output(env: &PluginEnv, pipe_name: String, output: String) -> Result<()> {
    env.senders
        .send_to_server(ServerInstruction::CliPipeOutput(pipe_name, output))
        .context("failed to send pipe output")
}

pub(super) fn message_to_plugin(
    env: &PluginEnv,
    mut message_to_plugin: MessageToPlugin,
) -> Result<()> {
    let tooltip_source = (env.plugin_config.location.display() == "yinz:compact-bar"
        && !env
            .plugin_config
            .initial_userspace_configuration
            .inner()
            .get("is_tooltip")
            .is_some_and(|v| v == "true")
        && message_to_plugin.plugin_url.as_deref() == Some("yinz:OWN_URL")
        && message_to_plugin.destination_plugin_id.is_none()
        && message_to_plugin
            .plugin_config
            .get("is_tooltip")
            .is_some_and(|v| v == "true")
        && matches!(
            message_to_plugin.message_name.as_str(),
            "launch_tooltip_if_not_launched" | "toggle_persisted_tooltip"
        ))
    .then_some((env.client_id, env.instance_id, env.generation));
    if message_to_plugin.plugin_url.as_deref() == Some("yinz:OWN_URL") {
        message_to_plugin.plugin_url = Some(env.plugin_config.location.display());
    }
    if !message_to_plugin.has_cwd() {
        message_to_plugin =
            message_to_plugin.new_plugin_instance_should_have_cwd(env.plugin_cwd.clone());
    }
    if !message_to_plugin.plugin_config.contains_key("caller_cwd") {
        message_to_plugin.plugin_config.insert(
            "caller_cwd".to_owned(),
            env.plugin_cwd.display().to_string(),
        );
    }
    env.senders
        .send_to_plugin(PluginInstruction::MessageFromPlugin {
            tooltip_source,
            source_plugin_id: env.plugin_id,
            message: message_to_plugin,
        })
        .context("failed to send message to plugin")
}

pub(super) fn unsubscribe(env: &PluginEnv, event_list: HashSet<EventType>) -> Result<()> {
    if event_list.contains(&EventType::StatusSegments)
        && let (Some(ui), Some(generation)) = (&env.ui, env.generation)
    {
        ui.unsubscribe(generation);
    }
    let background_subscriptions = {
        let mut subscriptions = env.subscriptions.lock().to_anyhow()?;
        subscriptions.retain(|k| !event_list.contains(k));
        env.routes_events_by_registry()
            .then(|| subscriptions.clone())
    };
    if background_subscriptions.is_some() {
        env.senders
            .send_to_plugin(PluginInstruction::PluginSubscribedToEvents(
                env.plugin_id,
                env.client_id,
                HashSet::new(),
                background_subscriptions,
                env.instance_id,
                false,
            ))?;
    }
    Ok(())
}

pub(super) fn set_selectable(env: &PluginEnv, selectable: bool) {
    env.senders
        .send_to_screen(ScreenInstruction::SetSelectable(
            PaneId::Plugin(env.plugin_id),
            selectable,
        ))
        .with_context(|| {
            format!(
                "failed to set plugin {} selectable from plugin {}",
                selectable,
                env.name()
            )
        })
        .non_fatal();
}

pub(super) fn show_cursor(env: &PluginEnv, cursor_position: Option<(usize, usize)>) {
    env.senders
        .send_to_screen(ScreenInstruction::ShowPluginCursor(
            env.plugin_id,
            env.client_id,
            cursor_position,
        ))
        .with_context(|| {
            format!(
                "failed to {} plugin cursor from plugin {}",
                if cursor_position.is_some() {
                    "show"
                } else {
                    "hide"
                },
                env.name()
            )
        })
        .non_fatal();
}

pub(super) fn get_cell_pixel_size(env: &mut PluginEnv) -> Result<TypedReply> {
    let (response_channel, receiver) = crossbeam::channel::bounded(1);
    env.senders
        .send_to_screen(ScreenInstruction::GetCellPixelSize {
            client_id: env.client_id,
            response_channel,
        })
        .context("request acting client's cell pixel size")?;
    let size = receiver
        .recv_timeout(Duration::from_secs(5))
        .context("wait for acting client's cell pixel size")?;
    if let Some(size) = &size {
        anyhow::ensure!(
            size.width != 0 && size.height != 0,
            "Cell pixel dimensions must be nonzero"
        );
        u32::try_from(size.width).map_err(|_| anyhow!("Cell width is too large"))?;
        u32::try_from(size.height).map_err(|_| anyhow!("Cell height is too large"))?;
    }
    Ok(TypedReply::CellPixelSize(size))
}

pub(super) fn get_plugin_ids(env: &mut PluginEnv) -> Result<TypedReply> {
    let ids = PluginIds {
        plugin_id: env.plugin_id,
        yinz_pid: ProcessId::new(process::id()),
        initial_cwd: env.plugin_cwd.display().to_string().into(),
        client_id: env.client_id,
        hostname: yinz_runtime::host_identity::host_display_name(),
        host_id: env.senders.context()?.host_id.clone(),
        max_session_name_bytes: Some(max_session_name_bytes(env.paths.socket_dir())),
        // Older external v1 readers reject unknown reply fields.
        session_incarnation: env.builtin_sdk.then(|| env.senders.session.incarnation()),
    };
    Ok(TypedReply::PluginIds(ids))
}

pub(super) fn max_session_name_bytes(socket_dir: &Path) -> usize {
    yinz_runtime::paths::max_session_name_bytes(socket_dir)
}

pub(super) fn get_yinz_version() -> Result<TypedReply> {
    Ok(TypedReply::String(VERSION.to_owned()))
}

pub(super) fn generate_random_name() -> Result<TypedReply> {
    Ok(TypedReply::String(generate_random_name_impl()))
}

/// Answer with the folder holding the user's own plugins.
///
/// An empty string means the folder could not be resolved at all, which is the same convention
/// `get_layout_dir` uses - a plugin that cannot be told where to write says so rather than
/// guessing at a path.
pub(super) fn get_user_plugin_dir(env: &mut PluginEnv) -> Result<TypedReply> {
    // Absolutized here as well as in `home.rs`, because this is the one place the folder crosses
    // into a plugin: a plugin has no cwd to join a relative path onto, so whatever route the
    // value took to `PluginEnv` it must arrive absolute or not at all.
    let user_plugin_dir = env
        .user_plugin_dir
        .clone()
        .or_else(|| env.paths.config().default_user_plugin_dir())
        .map(|dir| absolute_lexical(&dir));

    let user_plugin_dir_string = user_plugin_dir
        .and_then(|path| path.to_str().map(|s| s.to_string()))
        .unwrap_or_else(|| String::from(""));

    Ok(TypedReply::String(user_plugin_dir_string))
}

pub(super) fn get_session_environment_variables(env: &mut PluginEnv) -> Result<TypedReply> {
    let mut session_env_vars = env.session_env_vars.clone();
    session_env_vars.extend(yinz_runtime::envs::child_session_env(
        &env.server_session.current(),
    ));
    Ok(TypedReply::StringMap(session_env_vars))
}

/// Answer with the KDL configuration declared for one plugin alias.
///
/// An alias nobody declared answers with an empty map rather than an error: a plugin has
/// nothing different to do with "no such alias" than with "that alias configures nothing",
/// and this command must always write *something* back — the caller is blocked on a read.
pub(super) fn get_plugin_alias_configuration(
    env: &mut PluginEnv,
    alias: String,
) -> Result<TypedReply> {
    let configuration = env
        .plugin_aliases
        .lock()
        .unwrap()
        .aliases
        .get(&alias)
        .map(|run_plugin| run_plugin.configuration.inner().clone())
        .unwrap_or_default();

    Ok(TypedReply::StringMap(configuration))
}

pub(super) fn check_plugin(
    env: &mut PluginEnv,
    name: String,
    source: String,
    mode: yinz_types::authoring::PluginCheckMode,
) -> Result<TypedReply> {
    use yinz_plugin_authoring::manifest;
    use yinz_types::authoring::PluginCheckMode;
    let declared = std::path::Path::new(name.trim());
    yinz_runtime::plugin_location::validate_path(declared)?;
    if mode == PluginCheckMode::Syntax && manifest::explicit(declared) {
        yinz_plugin_authoring::authoring::validated_name(&name).map_err(|e| anyhow!(e))?;
        return Ok(TypedReply::PluginCheck(manifest::syntax(declared, &source)));
    }
    let dir = env
        .user_plugin_dir
        .clone()
        .or_else(|| env.paths.config().default_user_plugin_dir())
        .context("no plugin folder is configured; set user_plugin_dir")?;
    let path = manifest::managed(&dir, &name, true)?;
    if mode == PluginCheckMode::Syntax {
        return Ok(TypedReply::PluginCheck(manifest::syntax(&path, &source)));
    }
    // Semantic checks may read imports. Refuse symlinks in either authoring component.
    if path.is_symlink() || path.parent().is_some_and(std::path::Path::is_symlink) {
        return Err(anyhow!(
            "plugin file or folder is a symlink; refusing to check"
        ));
    }
    let report = if mode == PluginCheckMode::Format {
        manifest::format_refusal(&path, &source)
    } else {
        match yinz_config::plugins::ManifestSelection::new(path) {
            Ok(selection) => {
                let path = (env.registry.1)()
                    .find(|(k, _)| k == "PATH")
                    .map(|(_, v)| v);
                manifest::check(
                    &selection,
                    None,
                    Some(&source),
                    &env.registry.0,
                    path.as_deref(),
                )
                .0
            },
            Err(error) => manifest::failure(format!("{error:#}")),
        }
    };
    Ok(TypedReply::PluginCheck(report))
}

/// Read Screen's authoritative snapshot for a selected client.
fn client_timezone(
    env: &PluginEnv,
    client_id: yinz_types::internal_ids::ClientId,
) -> Result<yinz_runtime::client_time::ClientTimeZone> {
    let (response_channel, receiver) = crossbeam::channel::bounded(1);
    env.senders
        .send_to_screen(ScreenInstruction::GetClientTimezone {
            client_id,
            response_channel,
        })
        .context("request client timezone")?;
    receiver
        .recv_timeout(Duration::from_secs(5))
        .context("wait for client timezone")
}

pub(super) fn get_client_timezone(
    env: &mut PluginEnv,
    client_id: Option<yinz_types::internal_ids::ClientId>,
) -> Result<TypedReply> {
    let timezone = client_timezone(
        env,
        match client_id {
            Some(address) => env
                .senders
                .session
                .resolve_client(address)
                .context("timezone client has disconnected")?,
            None => env.client_id,
        },
    )?;
    Ok(TypedReply::NullableString(
        timezone.report().map(str::to_owned),
    ))
}

pub(super) fn get_local_utc_offset(
    env: &mut PluginEnv,
    epoch_ms: SignedUnixMillis,
    client_id: Option<yinz_types::internal_ids::ClientId>,
    timezone: Option<String>,
) -> Result<TypedReply> {
    use chrono::{Local, Offset, TimeZone};
    let offset = match (client_id, timezone) {
        (Some(_), Some(_)) => return Err(anyhow!("client_id and timezone are mutually exclusive")),
        (Some(client), None) => client_timezone(
            env,
            env.senders
                .session
                .resolve_client(client)
                .context("timezone client has disconnected")?,
        )?
        .utc_offset(epoch_ms.get()),
        (None, Some(zone)) => yinz_runtime::client_time::ClientTimeZone::from_client(Some(&zone))
            .utc_offset(epoch_ms.get()),
        // Preserve the legacy server-local behavior, including the out-of-range fallback.
        (None, None) => Some(
            Local
                .timestamp_millis_opt(epoch_ms.get())
                .single()
                .map(|at| at.offset().fix().local_minus_utc())
                .unwrap_or_else(|| Local::now().offset().fix().local_minus_utc()),
        ),
    };
    Ok(TypedReply::NullableSigned(offset))
}

pub(super) fn plugin_log_lines(
    env: &PluginEnv,
    name: &str,
    lines: usize,
    log_file: &Path,
) -> Result<String> {
    // Same lock order as set_log_selection. Release both before filesystem access.
    let (aliases, roots) = {
        let aliases = env.plugin_aliases.lock().unwrap();
        let roots = env.log_roots.lock().unwrap();
        (aliases.clone(), roots.clone())
    };
    let dir = roots
        .user
        .or_else(|| env.paths.config().default_user_plugin_dir());
    crate::plugin_authoring::resolve_log_target(
        name,
        dir.as_deref(),
        roots.site.as_deref(),
        &aliases,
        &env.plugin_cwd,
    )
    .and_then(|target| crate::plugin_authoring::log_target_tail(log_file, &target, lines))
}

/// Read a name, configured alias, or explicit source path using the caller's cwd.
pub(super) fn read_plugin_log(
    env: &mut PluginEnv,
    name: String,
    lines: usize,
) -> Result<TypedReply> {
    let result = plugin_log_lines(env, &name, lines, env.paths.log_file());
    Ok(TypedReply::String(result?))
}

pub(super) fn post_message_to(env: &PluginEnv, plugin_message: PluginMessage) -> Result<()> {
    let worker_name = plugin_message
        .worker_name
        .ok_or(anyhow!("Worker name not specified in message to worker"))?;
    if let Some(workers) = &env.workers {
        return workers.post(
            &worker_name,
            env.client_id,
            plugin_message.name,
            plugin_message.payload,
        );
    }
    env.senders
        .send_to_plugin(PluginInstruction::PostMessagesToPluginWorker(
            env.plugin_id,
            // workers are keyed in the PluginMap, so this is the owner and not the acting client
            env.owner_client_id,
            worker_name,
            vec![(plugin_message.name, plugin_message.payload)],
        ))
}

pub(super) fn post_message_to_plugin(env: &PluginEnv, plugin_message: PluginMessage) -> Result<()> {
    if let Some(worker_name) = plugin_message.worker_name {
        return Err(anyhow!(
            "Worker name (\"{}\") should not be specified in message to plugin",
            worker_name
        ));
    }
    if let Some(workers) = &env.workers {
        return env.senders.send_plugin_event(
            env.plugin_id,
            env.client_id,
            Some(workers.parent_generation),
            Event::CustomMessage(plugin_message.name, plugin_message.payload),
        );
    }
    env.senders
        .send_to_plugin(PluginInstruction::PostMessageToPlugin(
            env.plugin_id,
            env.client_id,
            plugin_message.name,
            plugin_message.payload,
        ))
}

pub(super) fn reconfigure(
    env: &PluginEnv,
    new_config: String,
    write_config_to_disk: bool,
) -> Result<()> {
    let err_context = || "Failed to reconfigure";
    let client_id = env.client_id;
    env.senders
        .send_to_server(ServerInstruction::Reconfigure {
            client_id,
            config: new_config,
            write_config_to_disk,
        })
        .with_context(err_context)?;
    Ok(())
}

pub(super) fn rebind_keys(
    env: &PluginEnv,
    keys_to_rebind: Vec<(InputMode, KeyWithModifier, Vec<Action>)>,
    keys_to_unbind: Vec<(InputMode, KeyWithModifier)>,
    write_config_to_disk: bool,
) -> Result<()> {
    let err_context = || "Failed to rebind_keys";
    let client_id = env.client_id;
    env.senders
        .send_to_server(ServerInstruction::RebindKeys {
            client_id,
            keys_to_rebind,
            keys_to_unbind,
            write_config_to_disk,
            plugin_id: None,
        })
        .with_context(err_context)?;
    Ok(())
}

/// An error means the outcome is unknown: the server may still have applied the change.
pub(super) fn rebind_keys_guarded(
    env: &PluginEnv,
    rebind: yinz_bus::server_instruction::GuardedRebind,
) -> Result<TypedReply> {
    let (reply, receiver) = crossbeam::channel::bounded(1);
    env.senders
        .send_to_server(ServerInstruction::RebindKeysGuarded {
            client_id: env.client_id,
            rebind: Box::new(rebind),
            reply,
        })
        .context("requesting a guarded key rebinding")?;
    receiver
        .recv_timeout(std::time::Duration::from_secs(30))
        .map(TypedReply::Rebind)
        .context("the server did not confirm the key rebinding")
}

/// Sets, replaces or removes this plugin's key layer for its client.
///
/// A worker acts under its parent's generation, so that both hold one layer and disposing the
/// parent removes it. Without an answer from the server the outcome is unknown.
///
/// The plugin thread hears of the change too: while there is a layer it checks that this plugin
/// is still running, since the layer can swallow keys without calling the plugin.
pub(super) fn set_input_layer(env: &PluginEnv, layer: Option<InputLayer>) -> Result<TypedReply> {
    if let Some(layer) = &layer {
        validate_input_layer(layer)?;
    }
    let generation = match &env.workers {
        Some(workers) => Some(workers.parent_generation),
        None => env.generation,
    }
    .context("this plugin has no running instance to own a key layer")?;
    let report_held = |held| {
        env.senders
            .send_to_plugin(PluginInstruction::InputLayerHeld {
                plugin_id: env.plugin_id,
                instance_id: env.instance_id,
                client_id: env.client_id,
                held,
            })
            .context("reporting a key layer change")
    };
    let (reply, receiver) = crossbeam::channel::bounded(1);
    {
        // The lock guards no data, so a poisoned one is as good.
        let _order = env
            .input_layer_order
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // Reported first, so that the plugin thread hears of the layer before it hears that the
        // client left.
        report_held(layer.is_some())?;
        env.senders
            .send_to_server(ServerInstruction::SetInputLayer {
                generation,
                client_id: Some(env.client_id),
                layer,
                reply: Some(reply),
            })
            .context("requesting a key layer change")?;
    }
    let outcome = receiver
        .recv_timeout(std::time::Duration::from_secs(30))
        .context("the server did not confirm the key layer change")?;
    if let Err(reason) = outcome {
        // Only a client that has left is refused, and it has no layers.
        report_held(false).non_fatal();
        bail!("the key layer was refused: {reason}");
    }
    Ok(TypedReply::Unit(()))
}

fn validate_input_layer(layer: &InputLayer) -> Result<()> {
    let spell = |keys: &[KeyWithModifier]| {
        let keys: Vec<_> = keys.iter().map(ToString::to_string).collect();
        keys.join(", ")
    };
    let mut seen = HashMap::new();
    for (index, binding) in layer.bindings.iter().enumerate() {
        let keys = binding.keys.as_slice();
        if keys.is_empty() {
            bail!("layer binding {index} has 0 keys; it must have at least one");
        }
        if let Some(first) = seen.insert(keys, index) {
            bail!(
                "layer binding {index} repeats the keys of binding {first} ({})",
                spell(keys)
            );
        }
    }
    // A prefix of another binding would leave it unclear whether to run it or wait.
    for (index, binding) in layer.bindings.iter().enumerate() {
        for length in 1..binding.keys.len() {
            let prefix = &binding.keys[..length];
            if let Some(shorter) = seen.get(prefix) {
                bail!(
                    "the keys of layer binding {shorter} ({}) start those of binding {index} ({})",
                    spell(prefix),
                    spell(&binding.keys)
                );
            }
        }
    }
    Ok(())
}

pub(super) fn register_default_keybindings(env: &PluginEnv, keybindings: String) -> Result<()> {
    let options = Options {
        layout_dir: env
            .layout_dir
            .clone()
            .or_else(|| env.paths.config().default_layout_dir()),
        ..Default::default()
    };
    let parsed =
        yinz_config::kdl::keybinds::from_string(keybindings, Keybinds::default(), &options)
            .map_err(|error| anyhow!("{error}"))?;
    let actions = parsed.0.values().flat_map(|keys| keys.values()).flatten();
    // A refused binding would only surprise the user. The plugin can correct it.
    if let Some(layout) = actions.filter_map(Action::unresolved_layout).next() {
        let error = yinz_config::layout_problems::message(layout, options.layout_dir.as_deref());
        return Err(anyhow!("Failed to load layout: {error}"));
    }
    let mut keys_to_rebind = vec![];
    for (mode, bindings) in parsed.0 {
        for (key, mut actions) in bindings {
            for action in &mut actions {
                if let Action::KeybindPipe {
                    name: Some(name),
                    plugin_id,
                    ..
                } = action
                    && name.starts_with("__yinz_default_keybinding:")
                {
                    *plugin_id = Some(env.plugin_id);
                }
            }
            keys_to_rebind.push((mode, key, actions));
        }
    }
    env.senders
        .send_to_server(ServerInstruction::RebindKeys {
            client_id: env.client_id,
            keys_to_rebind,
            keys_to_unbind: vec![],
            write_config_to_disk: false,
            plugin_id: Some(env.plugin_id),
        })
        .context("failed to register default keybindings")
}

pub(super) fn start_or_reload_plugin(env: &PluginEnv, url: &str) -> Result<()> {
    let error_msg = || format!("failed to start or reload plugin in plugin {}", env.name());
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let run_plugin_or_alias =
        yinz_runtime::plugin_location::run_plugin_or_alias_from_url(url, &None, None, Some(cwd))
            .map_err(|e| anyhow!("Failed to parse plugin location: {}", e))?;
    let action = Action::StartOrReloadPlugin {
        plugin: run_plugin_or_alias,
    };
    apply_action!(action, error_msg, env);
    Ok(())
}

pub(super) fn get_plugin_info(env: &mut PluginEnv, id: Option<PluginId>) -> Result<TypedReply> {
    let plugin_id = id.unwrap_or(env.plugin_id);
    let info = if plugin_id == env.plugin_id {
        Some((env.background, Some(env.surface == Surface::Pane)))
    } else {
        let panes = env.panes.lock().unwrap();
        panes
            .contains(plugin_id)
            .then(|| (panes.background(plugin_id), panes.presence(plugin_id)))
    };
    let info = info.map(|(background, pane)| yinz_types::data::PluginInstanceInfo {
        plugin_id,
        background,
        pane,
    });
    Ok(TypedReply::PluginInfo(info))
}

pub(super) fn get_plugin_ids_for_url(
    env: &mut PluginEnv,
    url: String,
    configuration: Option<BTreeMap<String, String>>,
) -> Result<TypedReply> {
    let (response_channel, response) = crossbeam::channel::bounded(1);
    let result = env
        .senders
        .send_to_plugin(PluginInstruction::GetPluginIdsForUrl {
            url,
            configuration,
            response_channel,
        })
        .context("send plugin identity query")
        .and_then(|()| {
            response
                .recv_timeout(std::time::Duration::from_secs(10))
                .context("receive plugin identity query")
        })
        .map_err(|error| format!("{error:#}"))
        .and_then(|result| result);
    Ok(TypedReply::Plugins(result.map_err(anyhow::Error::msg)?))
}

pub(super) fn reload_plugin_by_url(env: &PluginEnv, url: String) -> Result<()> {
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let run_plugin_or_alias =
        yinz_runtime::plugin_location::run_plugin_or_alias_from_url(&url, &None, None, Some(cwd))
            .map_err(|e| anyhow!("Failed to parse plugin location: {}", e))?;
    env.senders
        .send_to_plugin(PluginInstruction::ReloadPluginByUrl(run_plugin_or_alias))
        .with_context(|| format!("failed to reload plugin at {url}"))
}

pub(super) fn configuration_revision(env: &mut PluginEnv) -> Result<TypedReply> {
    let (reply, receiver) = crossbeam::channel::bounded(1);
    env.senders
        .send_to_server(ServerInstruction::GetConfigurationRevision(reply))
        .context("requesting configuration revision")?;
    let revision = receiver
        .recv_timeout(std::time::Duration::from_secs(30))
        .context("configuration editor did not reply")?
        .map_err(|e| anyhow!("{e}"))?;
    Ok(TypedReply::String(revision))
}

pub(super) fn configuration_editor(
    env: &mut PluginEnv,
    edit: Option<yinz_types::configuration::Edit>,
    theme: Option<String>,
) -> Result<TypedReply> {
    let (reply, receiver) = crossbeam::channel::bounded(1);
    env.senders
        .send_to_server(ServerInstruction::ConfigurationEditor { edit, theme, reply })
        .context("requesting configuration editor")?;
    let snapshot = receiver
        .recv_timeout(std::time::Duration::from_secs(30))
        .context("configuration editor did not reply")?
        .map_err(|e| anyhow!("{e}"))?;
    Ok(TypedReply::Configuration(snapshot))
}

pub(super) fn project_config(
    env: &mut PluginEnv,
    directory: PathBuf,
    write: Option<(String, Option<String>)>,
) -> Result<TypedReply> {
    let directory = if directory.is_absolute() {
        directory
    } else {
        env.plugin_cwd.join(directory)
    };
    let root = yinz_config::project_config::root(&directory).map_err(|e| anyhow!(e))?;
    let own = env
        .plugin_cwd
        .canonicalize()
        .context("cannot resolve plugin directory")?;
    if !root.starts_with(&own) && !has_permission(env, PermissionType::FullHdAccess) {
        return Err(anyhow!(
            "project configuration outside the plugin directory requires FullHdAccess"
        ));
    }
    let snapshot = if let Some((source, expected)) = write {
        yinz_config::project_config::access_root(&root, Some((&source, expected.as_deref())))
            .map_err(|e| anyhow!(e))?
    } else {
        yinz_config::project_config::access_root(&root, None).map_err(|e| anyhow!(e))?
    };
    Ok(TypedReply::ProjectConfig(snapshot))
}

pub(super) fn reload_plugin(env: &PluginEnv, plugin_id: PluginId) {
    let _ = env
        .senders
        .send_to_plugin(PluginInstruction::ReloadPluginWithId(plugin_id));
}

pub(super) fn load_new_plugin(
    env: &PluginEnv,
    url: String,
    config: BTreeMap<String, String>,
    load_in_background: bool,
    skip_plugin_cache: bool,
    cwd: Option<PathBuf>,
) {
    let url = if &url == "yinz:OWN_URL" {
        env.plugin_config.location.display()
    } else {
        url
    };
    let resolved_cwd = cwd.clone().unwrap_or_else(|| env.plugin_cwd.clone());
    let parsed = yinz_runtime::plugin_location::run_plugin_or_alias_from_url(
        &url,
        &Some(config),
        Some(&env.plugin_aliases.lock().unwrap()),
        Some(resolved_cwd.clone()),
    );
    let mut run_plugin_or_alias = match parsed {
        Ok(plugin) => plugin,
        Err(error) => {
            log::error!("Failed to load new plugin: {error}");
            return;
        },
    };
    if load_in_background {
        if let Some(cwd) = cwd
            && run_plugin_or_alias.get_initial_cwd().is_none()
        {
            run_plugin_or_alias.add_initial_cwd(&cwd);
        }
        let _ = env
            .senders
            .send_to_plugin(PluginInstruction::LoadBackgroundPlugin(
                run_plugin_or_alias,
                env.client_id,
            ));
    } else {
        let should_float = Some(true);
        let should_be_open_in_place = false;
        let pane_title = None;
        let tab_index = None;
        let pane_id_to_replace = None;
        let client_id = env.client_id;
        let size = Default::default();
        let cwd = Some(resolved_cwd);
        let skip_cache = skip_plugin_cache;
        let _ = env
            .senders
            .send_to_plugin(PluginInstruction::Load(Box::new(LoadPluginRequest {
                should_float,
                should_be_open_in_place,
                close_replaced_pane: false,
                pane_title,
                run_plugin_or_alias,
                tab_id: tab_index,
                pane_id_to_replace,
                client_id,
                size,
                cwd,
                focused_plugin_id: None,
                skip_cache,
                should_focus_plugin: None,
                floating_pane_coordinates: None,
                completion_tx: None,
                overlay_placement: None,
            })));
    }
}

pub(super) fn intercept_key_presses(env: &mut PluginEnv) {
    env.intercepting_key_presses = true;
    let _ = env
        .senders
        .send_to_screen(ScreenInstruction::InterceptKeyPresses(
            env.plugin_id,
            env.client_id,
        ));
}

pub(super) fn clear_key_presses_intercepts(env: &mut PluginEnv) {
    env.intercepting_key_presses = false;
    let _ = env
        .senders
        .send_to_screen(ScreenInstruction::ClearKeyPressesIntercepts(
            env.plugin_id,
            Some(env.client_id),
        ));
}

// Custom panic handler for plugins.
//
// This is called when a panic occurs in a plugin. Since most panics will likely originate in the
// code trying to deserialize an `Event` upon a plugin state update, we read some panic message,
// formatted as string from the plugin.
pub(super) fn report_panic(env: &PluginEnv, msg: &str) {
    log::error!("PANIC IN PLUGIN!\n\r{}", msg);
    handle_plugin_crash(
        env.plugin_id,
        env.generation,
        Some(env.instance_id),
        msg.to_owned(),
        env.senders.clone(),
    );
}

/// Use the host timezone database: an offset alone cannot distinguish CDT from other zones.
fn local_time(epoch_ms: SignedUnixMillis) -> Result<String> {
    let seconds = epoch_ms.get().div_euclid(1000);
    let mut local = std::mem::MaybeUninit::<libc::tm>::uninit();
    // SAFETY: both pointers refer to valid storage; localtime_r initializes local on success.
    let result = unsafe { libc::localtime_r(&seconds, local.as_mut_ptr()) };
    anyhow::ensure!(!result.is_null(), "local timestamp is out of range");
    let mut text = [0_u8; 256];
    // SAFETY: local was initialized above and strftime receives the buffer's actual size.
    let len = unsafe {
        libc::strftime(
            text.as_mut_ptr().cast(),
            text.len(),
            c"%b %e, %Y, %l:%M %p %Z".as_ptr(),
            local.as_ptr(),
        )
    };
    anyhow::ensure!(len > 0, "local date exceeded formatting buffer");
    Ok(std::str::from_utf8(&text[..len])
        .context("decoding local date")?
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" "))
}

pub(super) fn get_local_time(epoch_ms: SignedUnixMillis) -> Result<TypedReply> {
    Ok(TypedReply::String(
        local_time(epoch_ms)
            .context("formatting local date")
            .unwrap_or_else(|error| {
                Err::<(), _>(error).non_fatal();
                "Date unavailable".into()
            }),
    ))
}

#[cfg(test)]
#[path = "../unit/local_time.rs"]
mod local_time_tests;
