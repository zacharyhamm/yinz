use super::plugin_lifecycle_request;
use std::{fs, path::PathBuf};
use yinz_config::plugins::PluginConfig;
use yinz_types::{cli::PluginOperation, input::layout::RunPluginLocation};

#[test]
fn builtin_catalog_without_managed_directory() {
    let directory = tempfile::tempdir().unwrap();
    let paths =
        yinz_runtime::RuntimePaths::resolve(&yinz_runtime::PathInputs::for_root(directory.path()))
            .unwrap();
    let config = super::plugin_search_dirs(paths.config(), None, None, None);
    assert_eq!(config, (None, None));
    super::run_plugins(
        &paths,
        yinz_cli::args::Plugins::List {
            running: false,
            json: false,
        },
        &yinz_cli::args::CliArgs::default(),
    )
    .unwrap();
}

#[test]
fn relative_file_url_preserves_plugin_directory_fallback() {
    let directory = tempfile::tempdir().unwrap();
    let name = format!(
        "lifecycle-{}",
        directory.path().file_name().unwrap().to_string_lossy()
    );
    let declared = std::env::current_dir().unwrap().join(&name);
    assert!(!declared.exists());
    let path = yinz_test_support::stage_sdk_peer(directory.path(), &name, "").join("plugin.kdl");
    let request = plugin_lifecycle_request(
        PluginOperation::Start,
        Some(&format!("file:{name}")),
        None,
        None,
        Some(directory.path()),
        None,
    )
    .unwrap();
    let plugin = request.fallback.unwrap();
    assert_eq!(plugin.relative_path, Some(PathBuf::from(name)));
    assert_eq!(plugin.declared_path, Some(declared.clone()));
    assert_eq!(plugin.location, RunPluginLocation::File(declared));
    assert_eq!(
        PluginConfig::select_in(&plugin, [directory.path()])
            .unwrap()
            .local_manifest()
            .unwrap()
            .identity(),
        path
    );
}

#[test]
#[cfg(unix)]
fn symlink_file_url_preserves_declaration_for_identity_refresh() {
    use yinz_types::input::layout::RunPluginOrAlias;

    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().canonicalize().unwrap();
    let first = yinz_test_support::stage_sdk_peer(&root, "first", "").join("plugin.kdl");
    let second = yinz_test_support::stage_sdk_peer(&root, "second", "").join("plugin.kdl");
    let link = root.join("current");
    std::os::unix::fs::symlink(&first, &link).unwrap();
    let target = url::Url::from_file_path(&link).unwrap().to_string();
    let request = plugin_lifecycle_request(
        PluginOperation::Reload,
        Some(&target),
        None,
        None,
        None,
        None,
    )
    .unwrap();
    let plugin = request.fallback.unwrap();
    assert_eq!(plugin.relative_path, None);
    assert_eq!(plugin.declared_path, Some(link.clone()));
    assert_eq!(plugin.location, RunPluginLocation::File(first));

    fs::remove_file(&link).unwrap();
    std::os::unix::fs::symlink(&second, &link).unwrap();
    let mut plugin = RunPluginOrAlias::RunPlugin(plugin);
    yinz_runtime::plugin_location::refresh_file_identity(&mut plugin);
    let refreshed = plugin.get_run_plugin().unwrap();
    assert_eq!(refreshed.declared_path, Some(link));
    assert_eq!(refreshed.location, RunPluginLocation::File(second));
}

fn wire_inspect(name: &str, config: &super::Config) -> yinz_types::cli::PluginRequest {
    use prost::Message;
    use yinz_ipc::{
        client_server_contract::client_server_contract::ClientToServerMsg as Wire,
        ipc::ClientToServerMsg,
    };
    let caller = Some(super::TerminalId::new(7));
    let request = plugin_lifecycle_request(
        PluginOperation::Inspect,
        Some(name),
        Some(r#"{"variant":"one"}"#),
        Some(config),
        None,
        caller,
    )
    .unwrap();
    let proto: Wire = ClientToServerMsg::PluginRequest {
        request_id: "query".into(),
        request,
    }
    .try_into()
    .unwrap();
    let message: ClientToServerMsg = Wire::decode(proto.encode_to_vec().as_slice())
        .unwrap()
        .try_into()
        .unwrap();
    let ClientToServerMsg::PluginRequest { request, .. } = message else {
        panic!("missing Inspect")
    };
    assert_eq!(request.operation, PluginOperation::Inspect);
    assert_eq!(request.target.as_deref(), Some(name));
    assert_eq!(request.caller, caller);
    assert_eq!(request.configuration.as_ref().unwrap()["variant"], "one");
    assert!(request.candidates.is_empty());
    request
}

fn file_status(
    path: &std::path::Path,
    state: yinz_types::cli::PluginState,
) -> yinz_types::cli::PluginResponse {
    use yinz_types::{
        cli::{PluginResponse, PluginStatus},
        internal_ids::PluginId,
    };
    PluginResponse {
        plugins: vec![PluginStatus {
            runner_name: None,
            runner_version: None,
            protocol_version: None,

            id: PluginId::new(7),
            location: url::Url::from_file_path(path).unwrap().into(),
            state,
            configuration: Default::default(),
            background: true,
            shared: false,
            clients: vec![],
            pending_permissions: vec![],
            latest_error: None,
            pane: None,
            commands: vec![],
            subscriptions: vec![],
            permissions: Some(vec![]),
        }],
        ..Default::default()
    }
}

#[test]
#[cfg(unix)]
fn inspect_native_destination_and_retained_status_preserve_bytes() {
    for siblings in [*b"ab", [0xfe, 0xff]] {
        check_manifest_inspect(siblings);
    }
}

#[cfg(unix)]
fn check_manifest_inspect(siblings: [u8; 2]) {
    use nix::libc;
    use std::os::unix::{ffi::OsStringExt, fs::symlink};
    use yinz_server::plugin_authoring::LogIdentity;
    use yinz_types::{
        cli::{PluginResponse, PluginState},
        input::layout::RunPluginOrAlias,
    };
    let cwd = std::env::current_dir().unwrap();
    let tmp = tempfile::tempdir_in(&cwd).unwrap();
    let root = tmp.path();
    let [first, second] =
        siblings.map(|byte| root.join(std::ffi::OsString::from_vec(vec![b'%', b' ', byte])));
    for dir in [&first, &second] {
        match fs::create_dir(dir) {
            Ok(()) => {},
            Err(error)
                if dir.to_str().is_none()
                    && matches!(error.raw_os_error(), Some(libc::EILSEQ | libc::EINVAL)) =>
            {
                return;
            },
            Err(error) => panic!("creating {dir:?}: {error}"),
        }
    }
    let log = root.join("log");
    let markers = [&first, &second].map(|dir| {
        let file = dir.join("plugin.kdl");
        fs::write(&file, "invalid").unwrap();
        LogIdentity::manifest(&RunPluginLocation::File(file.clone()), &file).marker()
    });
    fs::write(&log, markers.join("\n")).unwrap();
    let link = root.join("tools");
    symlink(&first, &link).unwrap();
    let relative = link.strip_prefix(&cwd).unwrap().to_str().unwrap();
    let url = format!("file:{relative}");
    let mut config = super::Config::default();
    let run = yinz_runtime::plugin_location::run_plugin_from_url(&url).unwrap();
    assert_eq!(run.location, RunPluginLocation::File(first.clone()));
    config
        .background_plugins
        .insert(RunPluginOrAlias::RunPlugin(run.clone()));
    for name in ["tools", "plugin_7"] {
        config.plugins.aliases.insert(name.into(), run.clone());
    }
    for name in ["tools", &format!("./{relative}"), &url] {
        let decoded = wire_inspect(name, &config).fallback.unwrap();
        if !name.starts_with("./") {
            assert_eq!(decoded.declared_path.as_ref(), Some(&link));
            assert_eq!(decoded.relative_path, Some(relative.into()));
        }
        assert_eq!(
            PluginConfig::select_in(&decoded, [])
                .unwrap()
                .local_manifest()
                .unwrap()
                .identity(),
            first.join("plugin.kdl")
        );
    }
    assert!(wire_inspect("plugin_7", &config).fallback.is_none());
    let plain = wire_inspect("./keys/plugin.kdl", &config).fallback.unwrap();
    assert!(plain.relative_path.is_none() && plain.declared_path.is_none());
    let start = plugin_lifecycle_request(
        PluginOperation::Start,
        Some("tools"),
        None,
        Some(&config),
        None,
        None,
    )
    .unwrap();
    assert!(start.candidates.contains(&run));
    let mut response = file_status(&first.join("plugin.kdl"), PluginState::Failed);
    fs::remove_file(&link).unwrap();
    symlink(&second, &link).unwrap();
    config.plugins.aliases.insert(
        "tools".into(),
        yinz_runtime::plugin_location::run_plugin_from_url(&url).unwrap(),
    );
    fs::rename(&first, root.join("old")).unwrap();
    symlink(&second, &first).unwrap();
    let output = |name, status: Option<&PluginResponse>| {
        super::plugin_log_output(name, status, Some(&config), None, None, &log, 10).unwrap()
    };
    assert_eq!(
        output("plugin_7", Some(&response)),
        markers[0].clone() + "\n"
    );
    assert_eq!(output("tools", Some(&response)), markers[0].clone() + "\n");
    assert_eq!(output("tools", None), markers[1].clone() + "\n");
    assert_eq!(output("plugin_7", None), "");
    response.plugins[0].location = "file:relative".into();
    assert!(super::plugin_log_output(
        "tools",
        Some(&response),
        Some(&config),
        None,
        None,
        &log,
        10
    )
    .is_err());
    response.plugins.clear();
    assert_eq!(output("plugin_7", Some(&response)), "");
    assert_eq!(output("tools", Some(&response)), markers[1].clone() + "\n");
}

#[test]
fn offline_log_uses_selected_site_and_bootstrap() {
    use yinz_server::plugin_authoring::LogIdentity;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let home = root.join("home");
    let site = root.join("site");
    let search =
        yinz_runtime::ConfigSearch::new(Some(home.clone()), root.join("platform"), site.clone());
    let overlay = site.join("config.d");
    fs::create_dir_all(&overlay).unwrap();
    fs::write(
        overlay.join("plugins.kdl"),
        "plugins { example location=\"file:tools\"; }\n",
    )
    .unwrap();
    let (mut config, choice) = super::Config::select_named_config(None, None, &search).unwrap();
    assert_eq!(choice.site_dir(), Some(site.as_path()));
    let log = root.join("log");
    let custom = root.join("custom");
    let mut markers = Vec::new();
    for (index, base) in [site.join("plugins"), home.join("plugins"), custom.clone()]
        .into_iter()
        .enumerate()
    {
        if index == 2 {
            config.options.user_plugin_dir = Some(custom.clone());
        }
        let (user, site) = super::plugin_search_dirs(&search, Some(&config), Some(&choice), None);
        let lookup = |name| {
            super::plugin_log_output(
                name,
                None,
                Some(&config),
                user.as_deref(),
                site.as_deref(),
                &log,
                10,
            )
        };
        if index == 2 {
            assert!(site.is_none());
            assert!(lookup("example").is_err());
        }
        let file = base.join("tools/plugin.kdl");
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, "invalid").unwrap();
        let marker = LogIdentity::manifest(&RunPluginLocation::File(file.clone()), &file).marker();
        markers.push(marker.clone());
        fs::write(&log, markers.join("\n")).unwrap();
        assert!(lookup("./keys.scm").is_err());
        for target in ["./tools", "./tools/plugin.kdl", "file:tools", "example"] {
            assert_eq!(lookup(target).unwrap(), marker.clone() + "\n");
        }
    }
    let (_, fresh) = super::Config::select_named_config(None, None, &search).unwrap();
    assert!(fresh.site_dir().is_none());
}

#[test]
fn runner_status_json_is_additive_and_plain_text_escapes_controls() {
    use yinz_types::cli::{PluginResponse, PluginState};
    let mut response = file_status(&std::env::current_dir().unwrap(), PluginState::Running);
    let legacy = serde_json::to_value(&response).unwrap();
    for key in ["runner_name", "runner_version", "protocol_version"] {
        assert!(legacy["plugins"][0].get(key).is_none());
    }
    assert_eq!(
        serde_json::from_value::<PluginResponse>(legacy).unwrap(),
        response
    );
    let status = &mut response.plugins[0];
    assert_eq!(super::plugin_runner_column(status, false), "");
    status.runner_name = Some("peer\nname".into());
    status.runner_version = Some("2\r".into());
    status.protocol_version = Some(1);
    assert_eq!(
        super::plugin_runner_column(status, false),
        r" runner: peer\nname version: 2\r protocol: 1"
    );
    let row = super::plugin_list_row(&response.plugins[0]).unwrap();
    response.plugins[0].commands = vec![yinz_types::plugin_commands::CommandInfo {
        name: "pr.open".into(),
        description: "Opens it. Payload: {}".into(),
    }];
    assert_eq!(super::plugin_list_row(&response.plugins[0]).unwrap(), row);
    let json = serde_json::to_string(&response).unwrap();
    assert_eq!(
        serde_json::from_str::<PluginResponse>(&json).unwrap(),
        response
    );
    // A server that predates commands sends no list.
    let mut older = serde_json::to_value(&response).unwrap();
    let commands = older["plugins"][0]
        .as_object_mut()
        .unwrap()
        .remove("commands");
    assert_eq!(
        commands,
        Some(serde_json::json!([{"name":"pr.open","description":"Opens it. Payload: {}"}]))
    );
    let older = serde_json::from_value::<PluginResponse>(older).unwrap();
    assert!(older.plugins[0].commands.is_empty());

    // Registrations, hooks and interceptors reach only the JSON.
    let bare = serde_json::to_value(&response).unwrap();
    assert_eq!(bare["plugins"][0]["subscriptions"], serde_json::json!([]));
    assert_eq!(bare["plugins"][0]["permissions"], serde_json::json!([]));
    for key in ["hooks", "key_interceptors"] {
        assert!(bare.get(key).is_none(), "{key} is only for List");
    }
    assert!(bare.get("key_bindings").is_none(), "only for Keys");
    let mut full = response.clone();
    full.plugins[0].subscriptions = vec!["PaneUpdate".into(), "AddedLater".into()];
    full.plugins[0].permissions = Some(vec!["ReadApplicationState".into()]);
    full.hooks = Some([("agent_exit".into(), "yinz:agent-exit".into())].into());
    full.key_interceptors = Some(
        [(
            yinz_types::internal_ids::ClientId::new(3),
            yinz_types::internal_ids::PluginId::new(7),
        )]
        .into(),
    );
    assert_eq!(super::plugin_list_row(&full.plugins[0]).unwrap(), row);
    let value = serde_json::to_value(&full).unwrap();
    assert_eq!(value["key_interceptors"], serde_json::json!({"3": 7}));
    assert!(value.get("key_bindings").is_none(), "only for Keys");
    assert_eq!(
        serde_json::from_str::<PluginResponse>(&value.to_string()).unwrap(),
        full
    );
    assert_eq!(
        serde_json::from_value::<PluginResponse>(value.clone()).unwrap(),
        full
    );
    // A server that predates them sends none of the four.
    let mut older = value;
    for key in ["hooks", "key_interceptors"] {
        older.as_object_mut().unwrap().remove(key).unwrap();
    }
    for key in ["subscriptions", "permissions"] {
        let plugin = older["plugins"][0].as_object_mut().unwrap();
        plugin.remove(key).unwrap();
    }
    let older = serde_json::from_value::<PluginResponse>(older).unwrap();
    assert!(older.plugins[0].subscriptions.is_empty());
    assert_eq!(older.plugins[0].permissions, None);
    assert_eq!((older.hooks, older.key_interceptors), (None, None));
    // A builtin holds every permission.
    full.plugins[0].permissions = None;
    let builtin = serde_json::to_value(&full).unwrap();
    assert_eq!(
        builtin["plugins"][0].get("permissions"),
        Some(&serde_json::Value::Null)
    );
    #[derive(serde::Deserialize)]
    struct OldStatus {
        state: PluginState,
    }
    assert_eq!(
        serde_json::from_str::<OldStatus>(&serde_json::to_string(&response.plugins[0]).unwrap())
            .unwrap()
            .state,
        PluginState::Running
    );
}

#[test]
fn log_runtime_reports_each_copy_and_unavailable_status() {
    use super::plugin_log_runtime;
    use yinz_types::cli::PluginState;
    let mut response = file_status(&std::env::current_dir().unwrap(), PluginState::Loading);
    let mut second = response.plugins[0].clone();
    second.id = yinz_types::internal_ids::PluginId::new(8);
    second.runner_name = Some("second".into());
    response.plugins.push(second);
    assert_eq!(
        plugin_log_runtime(Some(&response), None, false),
        "plugin_7: loading (pane: pending), plugin_8: loading (pane: pending) runner: second"
    );
    response.plugins.clear();
    assert_eq!(
        plugin_log_runtime(Some(&response), None, false),
        "not loaded"
    );
    assert_eq!(
        plugin_log_runtime(None, Some("no available session"), false),
        "runtime status unknown: no available session"
    );
    assert_eq!(
        plugin_log_runtime(None, None, false),
        "runtime status unknown"
    );
}

#[test]
fn failed_status_labels_only_surviving_runner_details_in_plain_output() {
    use super::{plugin_list_row, plugin_log_runtime};
    use yinz_types::cli::PluginState::{Failed, Running};

    let details = " runner: script version: 3 protocol: 1";
    for (state, has_runner, label) in [
        (Running, true, ""),
        (Failed, true, " surviving copies:"),
        (Failed, false, ""),
    ] {
        let mut response = file_status(&std::env::current_dir().unwrap(), state);
        let plugin = &mut response.plugins[0];
        plugin.pane = Some(false);
        if state == Failed {
            plugin.latest_error = Some("runner exited with exit status: 28".into());
        }
        if has_runner {
            plugin.runner_name = Some("script".into());
            plugin.runner_version = Some("3".into());
            plugin.protocol_version = Some(1);
        }
        let state = if state == Failed { "failed" } else { "running" };
        let runner = if has_runner { details } else { "" };
        assert_eq!(
            plugin_list_row(plugin).unwrap(),
            format!(
                "plugin_7 {state} {} {{}} pane: no (headless){label}{runner}",
                plugin.location
            )
        );
        let header = format!("plugin_7: {state} (pane: no (headless))");
        assert_eq!(
            plugin_log_runtime(Some(&response), None, false),
            format!("{header}{label}{runner}")
        );
        assert_eq!(
            plugin_log_runtime(Some(&response), None, true),
            format!("{header}{runner}")
        );
    }
}
