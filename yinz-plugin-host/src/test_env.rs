use crate::plugin_map::PluginEnv;
use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use yinz_bus::thread_bus::ThreadSenders;
use yinz_config::plugins::PluginConfig;
use yinz_storage::data_access::DataAccess;
use yinz_types::input::layout::RunPluginLocation;
use yinz_types::internal_ids::TabId;

/// Paths under one scratch root that lives as long as the test process, so a fixture's
/// `/tmp`, log and caches never touch the developer's own.
pub(crate) fn test_paths() -> Arc<yinz_runtime::RuntimePaths> {
    static ROOT: std::sync::LazyLock<tempfile::TempDir> =
        std::sync::LazyLock::new(|| tempfile::tempdir().expect("create test path root"));
    Arc::new(
        yinz_runtime::RuntimePaths::resolve(&yinz_runtime::PathInputs::for_root(ROOT.path()))
            .expect("resolve test paths"),
    )
}

/// The context test senders carry: [`test_paths`] and a fixed host id.
pub(crate) fn test_context() -> Arc<yinz_runtime::RuntimeContext> {
    Arc::new(yinz_runtime::RuntimeContext::new(
        test_paths(),
        yinz_types::internal_ids::HostId::new("test-host"),
    ))
}

pub(crate) fn test_env() -> PluginEnv {
    PluginEnv {
        client_configurations: Default::default(),
        builtin_sdk: false,
        detached_callback_owner: None,
        registry: Default::default(),
        worker_image: None,
        manifest_attempt: Default::default(),
        runner: None,
        postcard: Default::default(),
        fixed_grants: false,
        paths: test_paths(),
        issued_actors: Default::default(),
        ui: None,
        web: Default::default(),
        web_pending: Default::default(),
        yinz_data_dir: Default::default(),
        background: false,
        panes: Default::default(),
        surface: crate::plugin_panes::Surface::Pane,
        pick_request: None,
        pick_cancelled: None,
        pick_opening: None,

        plugin_id: crate::PluginId::new(1),
        instance_id: Default::default(),
        unavailable: Default::default(),
        cancel: Default::default(),
        client_id: crate::ClientId::new(1),
        owner_client_id: crate::ClientId::new(1),
        data_owner: yinz_runtime::plugin_location::location_url(&RunPluginLocation::File(
            "test-plugin.kdl".into(),
        )),
        plugin_config: PluginConfig {
            repository_root: None,
            installed_commit: None,
            manifest: None,
            path: PathBuf::from("test-plugin.kdl"),
            _allow_exec_host_cmd: false,
            location: RunPluginLocation::File(PathBuf::from("test-plugin.kdl")),
            initial_userspace_configuration: Default::default(),
            initial_cwd: None,
            relative_path: None,
        },
        permissions: Arc::new(Mutex::new(None)),
        permissions_requested: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        senders: ThreadSenders {
            context: Some(test_context()),
            ..Default::default()
        }
        .or_sink(),
        plugin_own_data_dir: PathBuf::from("."),
        temporary_data_dir: None,
        data_access: Arc::new(DataAccess::sqlite(&PathBuf::from("."))),
        watch_generations: Default::default(),
        input_layer_order: Default::default(),
        plugin_own_cache_dir: PathBuf::from("."),
        tab_index: Some(TabId::new(0)),
        path_to_default_shell: PathBuf::from("."),
        default_shell: None,
        plugin_cwd: PathBuf::from("."),
        filesystem_watcher: None,
        session_env_vars: BTreeMap::new(),
        // Never the process environment: tests run on threads that share it.
        server_session: crate::ServerSession::Fixed(Default::default()),
        log_roots: Default::default(),
        plugin_aliases: Arc::new(Mutex::new(Default::default())),
        input_pipes_to_unblock: Arc::new(Mutex::new(HashSet::new())),
        input_pipes_to_block: Arc::new(Mutex::new(HashSet::new())),
        layout_dir: None,
        user_plugin_dir: None,
        resolved_source_path: None,
        default_mode: Default::default(),
        subscriptions: Arc::new(Mutex::new(HashSet::new())),
        keybinds: Default::default(),
        intercepting_key_presses: false,
        cancel_tripped: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        palette_request: None,
        generation: None,
        session_preparations: Default::default(),
        workers: None,
    }
}

pub(crate) fn notification(
    generation: u64,
    client: crate::ClientId,
    event: yinz_types::data::Event,
) -> crate::PluginInstruction {
    let (tx, rx) = yinz_runtime::channels::unbounded();
    let senders = ThreadSenders {
        to_plugin: Some(yinz_runtime::channels::SenderWithContext::new(tx)),
        ..Default::default()
    };
    senders
        .send_plugin_event(crate::PluginId::new(1), client, Some(generation), event)
        .unwrap();
    rx.recv_timeout(crate::reply_verifier::default_timeout())
        .unwrap()
        .0
}

pub(crate) fn queued(
    generation: u64,
    client: crate::ClientId,
    event: yinz_types::data::Event,
) -> yinz_bus::thread_bus::PluginReplyId {
    let crate::PluginInstruction::PluginReply(_, _, _, _, reply) =
        notification(generation, client, event)
    else {
        panic!("missing mailbox")
    };
    reply
}

pub(crate) fn reference_config(path: std::path::PathBuf) -> yinz_config::plugins::PluginConfig {
    use yinz_config::plugins::PluginConfig;
    use yinz_types::input::layout::RunPluginLocation;
    PluginConfig {
        location: RunPluginLocation::File(path.clone()),
        path,
        initial_userspace_configuration: Default::default(),
        _allow_exec_host_cmd: false,
        initial_cwd: None,
        relative_path: None,
        repository_root: None,
        installed_commit: None,
        manifest: None,
    }
}
