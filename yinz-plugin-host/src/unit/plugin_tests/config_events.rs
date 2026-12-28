use super::*;
use yinz_types::internal_ids::ContextMenuRequestId;
use yinz_types::internal_ids::TabId;

#[test]
#[serial(plugin_tests)]
pub fn generate_random_name_permission_denied() {
    let temp_folder = tempdir().unwrap();
    let fixture = external_fixture(temp_folder.path(), &[]);
    let plugin_host_folder = PathBuf::from(temp_folder.path());
    let (plugin_thread_sender, screen_receiver, teardown) =
        owned_default(Some(plugin_host_folder), None);

    let client_id = ClientId::new(1);

    // The permission is denied, so the fixture must never get a name to print.
    let received_screen_instructions = teardown.screen_log(screen_receiver);

    let plugin_should_float = Some(false);
    let plugin_title = Some("test_plugin".to_owned());
    let run_plugin = RunPluginOrAlias::RunPlugin(RunPlugin {
        _allow_exec_host_cmd: false,
        location: RunPluginLocation::File(fixture),
        configuration: Default::default(),
        ..Default::default()
    });
    let tab_index = 1;
    let size = Size {
        cols: 121,
        rows: 20,
    };

    let _ = plugin_thread_sender.send(PluginInstruction::AddClient(client_id));
    let _ = plugin_thread_sender.send(PluginInstruction::Load(Box::new(LoadPluginRequest {
        should_float: plugin_should_float,
        should_be_open_in_place: false,
        close_replaced_pane: false,
        pane_title: plugin_title,
        run_plugin_or_alias: run_plugin,
        tab_id: Some(TabId::new(tab_index)),
        pane_id_to_replace: None,
        client_id,
        size,
        cwd: None,
        focused_plugin_id: None,
        skip_cache: false,
        should_focus_plugin: None,
        floating_pane_coordinates: None,
        completion_tx: None,
        overlay_placement: None,
    })));

    // The key has to reach the plugin after the denial, or the test is about something else.
    observed!(
        teardown,
        received_screen_instructions.render("Received events:")
    );

    // Send Ctrl+Shift+A to trigger generate_random_name()
    let _ = plugin_thread_sender.send(PluginInstruction::Update(vec![(
        None,
        Some(client_id),
        Event::Key(
            KeyWithModifier::new(BareKey::Char('a'))
                .with_ctrl_modifier()
                .with_shift_modifier(),
        ),
    )]));

    // Either outcome the fixture can print. Listing the success too keeps a wrongly granted
    // command from timing out here instead of failing the assertion below.
    observed!(
        teardown,
        received_screen_instructions.handled(
            yinz_types::internal_ids::PluginId::new(0),
            &["Generated name", "empty name"],
        )
    );

    // Everything the plugin thread will ever send has been sent once teardown has joined it, and
    // the observer returns when the last sender is gone.
    teardown.finish();

    // The denied command answers with an empty name; the guest does not trap on it.
    let frames: Vec<String> = rendered_assets(&received_screen_instructions.lock())
        .into_iter()
        .map(|(_, frame)| frame)
        .collect();
    assert!(
        frames.iter().any(|frame| frame.contains("empty name")),
        "the fixture reports the empty name, got: {frames:?}"
    );
    assert!(
        !received_screen_instructions.lock().iter().any(|instruction| {
            matches!(
                instruction,
                ScreenInstruction::UpdatePluginLoadingStage(_, indication) if indication.is_error()
            )
        }),
        "a denied command must not trap the guest"
    );

    let plugin_bytes_with_name = received_screen_instructions.lock().iter().find_map(|i| {
        if let ScreenInstruction::PluginBytes(plugin_render_assets) = i {
            for plugin_render_asset in plugin_render_assets {
                let plugin_bytes = plugin_render_asset.bytes.clone();
                let plugin_bytes = String::from_utf8_lossy(plugin_bytes.as_slice()).to_string();
                if plugin_bytes.contains("Generated name") {
                    return Some(plugin_bytes);
                }
            }
        }
        None
    });

    // Should be None because permission was denied
    assert_snapshot!(format!("{:#?}", plugin_bytes_with_name));
}

#[test]
#[serial(plugin_tests)]
pub fn save_layout_permission_denied() {
    let temp_folder = tempdir().unwrap();
    let fixture = external_fixture(temp_folder.path(), &[]);
    let plugin_host_folder = PathBuf::from(temp_folder.path());
    let (plugin_thread_sender, screen_receiver, teardown) =
        owned_default(Some(plugin_host_folder), None);

    let client_id = ClientId::new(1);

    // The permission is denied, so the save must fail rather than succeed.
    let received_screen_instructions = teardown.screen_log(screen_receiver);

    let plugin_should_float = Some(false);
    let plugin_title = Some("test_plugin".to_owned());
    let run_plugin = RunPluginOrAlias::RunPlugin(RunPlugin {
        _allow_exec_host_cmd: false,
        location: RunPluginLocation::File(fixture),
        configuration: Default::default(),
        ..Default::default()
    });
    let tab_index = 1;
    let size = Size {
        cols: 121,
        rows: 20,
    };

    let _ = plugin_thread_sender.send(PluginInstruction::AddClient(client_id));
    let _ = plugin_thread_sender.send(PluginInstruction::Load(Box::new(LoadPluginRequest {
        should_float: plugin_should_float,
        should_be_open_in_place: false,
        close_replaced_pane: false,
        pane_title: plugin_title,
        run_plugin_or_alias: run_plugin,
        tab_id: Some(TabId::new(tab_index)),
        pane_id_to_replace: None,
        client_id,
        size,
        cwd: None,
        focused_plugin_id: None,
        skip_cache: false,
        should_focus_plugin: None,
        floating_pane_coordinates: None,
        completion_tx: None,
        overlay_placement: None,
    })));

    // The key has to reach the plugin after the denial, or the test is about something else.
    observed!(
        teardown,
        received_screen_instructions.render("Received events:")
    );

    // Send Ctrl+Alt+A to trigger save_layout()
    let _ = plugin_thread_sender.send(PluginInstruction::Update(vec![(
        None,
        Some(client_id),
        Event::Key(
            KeyWithModifier::new(BareKey::Char('a'))
                .with_ctrl_modifier()
                .with_alt_modifier(),
        ),
    )]));

    // Either outcome the fixture can print, so that a wrongly granted save fails the assertion
    // below rather than timing out here.
    observed!(
        teardown,
        received_screen_instructions.handled(
            yinz_types::internal_ids::PluginId::new(0),
            &["Save layout success", "Save layout error"],
        )
    );

    // Everything the plugin thread will ever send has been sent once teardown has joined it, and
    // the observer returns when the last sender is gone.
    teardown.finish();

    let plugin_bytes_with_save = received_screen_instructions.lock().iter().find_map(|i| {
        if let ScreenInstruction::PluginBytes(plugin_render_assets) = i {
            for plugin_render_asset in plugin_render_assets {
                let plugin_bytes = plugin_render_asset.bytes.clone();
                let plugin_bytes = String::from_utf8_lossy(plugin_bytes.as_slice()).to_string();
                if plugin_bytes.contains("Save layout success") {
                    return Some(plugin_bytes);
                }
            }
        }
        None
    });

    // Should be None because permission was denied
    assert_snapshot!(format!("{:#?}", plugin_bytes_with_save));
    // The denied command gets no reply, which the fixture reports as a save error: the key was
    // handled, and handled as a failure.
    assert!(
        rendered_assets(&received_screen_instructions.lock())
            .iter()
            .any(|(_, frame)| frame.contains("Save layout error")),
        "the denied save should have been reported as an error by the fixture"
    );
}

#[test]
#[serial(plugin_tests)]
pub fn plugin_receives_config_change_event() {
    let temp_folder = tempdir().unwrap();
    let fixture = external_fixture(temp_folder.path(), &[PermissionType::ReadApplicationState]);
    let (plugin_thread_sender, screen_receiver, teardown) = owned_default(None, None);

    let mut initial_config = BTreeMap::new();
    initial_config.insert("theme".to_owned(), "dark".to_owned());
    initial_config.insert("size".to_owned(), "large".to_owned());

    let plugin_should_float = Some(false);
    let plugin_title = Some("test_plugin".to_owned());
    let run_plugin = RunPluginOrAlias::RunPlugin(RunPlugin {
        _allow_exec_host_cmd: false,
        location: RunPluginLocation::File(fixture.clone()),
        configuration: PluginUserConfiguration::new(initial_config.clone()),
        ..Default::default()
    });

    let tab_index = 1;
    let client_id = ClientId::new(1);
    let size = Size {
        cols: 121,
        rows: 20,
    };

    let received_screen_instructions = teardown.screen_log(screen_receiver);

    let _ = plugin_thread_sender.send(PluginInstruction::AddClient(client_id));
    let _ = plugin_thread_sender.send(PluginInstruction::Load(Box::new(LoadPluginRequest {
        should_float: plugin_should_float,
        should_be_open_in_place: false,
        close_replaced_pane: false,
        pane_title: plugin_title,
        run_plugin_or_alias: run_plugin.clone(),
        tab_id: Some(TabId::new(tab_index)),
        pane_id_to_replace: None,
        client_id,
        size,
        cwd: None,
        focused_plugin_id: None,
        skip_cache: false,
        should_focus_plugin: None,
        floating_pane_coordinates: None,
        completion_tx: None,
        overlay_placement: None,
    })));

    observed!(
        teardown,
        received_screen_instructions.render("Received events:")
    );

    let mut new_config = BTreeMap::new();
    new_config.insert("theme".to_owned(), "light".to_owned()); // Changed
    new_config.insert("size".to_owned(), "small".to_owned()); // Changed

    let mut plugin_aliases = PluginAliases::default();
    plugin_aliases.aliases.insert(
        "test_plugin".to_owned(),
        RunPlugin {
            _allow_exec_host_cmd: false,
            location: RunPluginLocation::File(fixture.clone()),
            configuration: PluginUserConfiguration::new(new_config.clone()),
            ..Default::default()
        },
    );

    let _ = plugin_thread_sender.send(PluginInstruction::DetectPluginConfigChanges(plugin_aliases));

    let frame = observed!(
        teardown,
        received_screen_instructions.render("PluginConfigurationChanged")
    );
    teardown.finish();
    assert!(
        fixture_events(frame.as_bytes()).contains(&Event::PluginConfigurationChanged(new_config))
    );
}

#[test]
#[serial(plugin_tests)]
pub fn plugin_does_not_receive_event_when_config_unchanged() {
    // Test that plugin does NOT receive event when config hasn't changed
    let temp_folder = tempdir().unwrap();
    let fixture = external_fixture(temp_folder.path(), &[PermissionType::ReadApplicationState]);
    let (plugin_thread_sender, screen_receiver, teardown) = owned_default(None, None);

    // Initial plugin configuration
    let mut initial_config = BTreeMap::new();
    initial_config.insert("theme".to_owned(), "dark".to_owned());

    let plugin_should_float = Some(false);
    let plugin_title = Some("test_plugin".to_owned());
    let run_plugin = RunPluginOrAlias::RunPlugin(RunPlugin {
        _allow_exec_host_cmd: false,
        location: RunPluginLocation::File(fixture.clone()),
        configuration: PluginUserConfiguration::new(initial_config.clone()),
        ..Default::default()
    });

    let tab_index = 1;
    let client_id = ClientId::new(1);
    let size = Size {
        cols: 121,
        rows: 20,
    };

    let received_screen_instructions = teardown.screen_log(screen_receiver);

    // Load plugin
    let _ = plugin_thread_sender.send(PluginInstruction::AddClient(client_id));
    let _ = plugin_thread_sender.send(PluginInstruction::Load(Box::new(LoadPluginRequest {
        should_float: plugin_should_float,
        should_be_open_in_place: false,
        close_replaced_pane: false,
        pane_title: plugin_title,
        run_plugin_or_alias: run_plugin.clone(),
        tab_id: Some(TabId::new(tab_index)),
        pane_id_to_replace: None,
        client_id,
        size,
        cwd: None,
        focused_plugin_id: None,
        skip_cache: false,
        should_focus_plugin: None,
        floating_pane_coordinates: None,
        completion_tx: None,
        overlay_placement: None,
    })));

    observed!(
        teardown,
        received_screen_instructions.render("Received events:")
    );

    // Send SAME configuration (unchanged)
    let mut plugin_aliases = PluginAliases::default();
    plugin_aliases.aliases.insert(
        "test_plugin".to_owned(),
        RunPlugin {
            _allow_exec_host_cmd: false,
            location: RunPluginLocation::File(fixture.clone()),
            configuration: PluginUserConfiguration::new(initial_config.clone()), // SAME config
            ..Default::default()
        },
    );

    let _ = plugin_thread_sender.send(PluginInstruction::DetectPluginConfigChanges(plugin_aliases));

    // Send an unrelated event to trigger a render
    let _ = plugin_thread_sender.send(PluginInstruction::Update(vec![(
        None,
        Some(client_id),
        Event::InputReceived,
    )]));

    observed!(
        teardown,
        received_screen_instructions.render("InputReceived")
    );
    teardown.finish();

    // Verify plugin did NOT receive PluginConfigurationChanged event
    let plugin_renders = received_screen_instructions
        .lock()
        .iter()
        .filter_map(|i| {
            if let ScreenInstruction::PluginBytes(plugin_render_assets) = i {
                plugin_render_assets.first().map(|plugin_render_asset| {
                    let plugin_bytes = plugin_render_asset.bytes.clone();
                    String::from_utf8_lossy(plugin_bytes.as_slice()).to_string()
                })
            } else {
                None
            }
        })
        .collect::<Vec<_>>();

    assert!(
        !plugin_renders
            .iter()
            .any(|r| r.contains("PluginConfigurationChanged")),
        "Plugin should NOT receive PluginConfigurationChanged when config unchanged"
    );
}

#[test]
#[serial(plugin_tests)]
pub fn get_session_environment_variables_plugin_command() {
    let temp_folder = tempdir().unwrap();
    let fixture = external_fixture(
        temp_folder.path(),
        &[PermissionType::ReadSessionEnvironmentVariables],
    );
    let plugin_host_folder = PathBuf::from(temp_folder.path());

    let mut test_env_vars = std::collections::BTreeMap::new();
    test_env_vars.insert("TEST_ENV_VAR_1".to_string(), "test_value_123".to_string());
    test_env_vars.insert(
        "TEST_ENV_VAR_2".to_string(),
        "another_test_value".to_string(),
    );
    test_env_vars.insert("PATH".to_string(), "/usr/bin:/bin".to_string());

    let (plugin_thread_sender, screen_receiver, teardown) = owned_default(
        Some(plugin_host_folder.clone()),
        Some(test_env_vars.clone()),
    );

    let client_id = ClientId::new(1);
    // Logs until disconnect rather than for a fixed number of renders: the fixture watches its
    // host folder, where the permission cache is written, so filesystem-event renders race with
    // the key's and the frame this test is after need not be among the first few.
    let received_screen_instructions = teardown.screen_log(screen_receiver);

    let plugin_should_float = Some(false);
    let plugin_title = Some("test_plugin".to_owned());
    let run_plugin = RunPluginOrAlias::RunPlugin(RunPlugin {
        _allow_exec_host_cmd: false,
        location: RunPluginLocation::File(fixture),
        configuration: Default::default(),
        ..Default::default()
    });
    let tab_index = 1;
    let size = Size {
        cols: 121,
        rows: 20,
    };

    let _ = plugin_thread_sender.send(PluginInstruction::AddClient(client_id));
    let _ = plugin_thread_sender.send(PluginInstruction::Load(Box::new(LoadPluginRequest {
        should_float: plugin_should_float,
        should_be_open_in_place: false,
        close_replaced_pane: false,
        pane_title: plugin_title,
        run_plugin_or_alias: run_plugin,
        tab_id: Some(TabId::new(tab_index)),
        pane_id_to_replace: None,
        client_id,
        size,
        cwd: None,
        focused_plugin_id: None,
        skip_cache: false,
        should_focus_plugin: None,
        floating_pane_coordinates: None,
        completion_tx: None,
        overlay_placement: None,
    })));

    observed!(
        teardown,
        received_screen_instructions.render("Received events:")
    );

    let _ = plugin_thread_sender.send(PluginInstruction::Update(vec![(
        None,
        Some(client_id),
        Event::Key(
            KeyWithModifier::new(BareKey::Char('j'))
                .with_ctrl_modifier()
                .with_shift_modifier(),
        ),
    )]));

    observed!(
        teardown,
        received_screen_instructions.render("Got environment variables")
    );
    teardown.finish();

    let frame = rendered_assets(&received_screen_instructions.lock())
        .into_iter()
        .map(|(_, frame)| frame)
        .find(|frame| frame.starts_with("Got environment variables: "))
        .unwrap();
    let variables: BTreeMap<String, String> = serde_json::from_str(
        frame
            .trim()
            .strip_prefix("Got environment variables: ")
            .unwrap(),
    )
    .unwrap();
    test_env_vars.insert("YINZ".into(), "0".into());
    test_env_vars.insert("YINZ_SESSION_NAME".into(), "yinz-test".into());
    assert_eq!(variables, test_env_vars);
}

/// The plugin thread holds the hook bindings and the configured context menu as state captured at
/// session start, so a reload that does not hand the new ones over leaves every hook point and
/// every right-click answering out of the config the session began with.
#[test]
#[serial(plugin_tests)]
pub fn a_reload_replaces_the_hooks_and_the_configured_context_menu() {
    use yinz_types::input::context_menu::ContextMenu;
    use yinz_types::input::hooks::Hooks;
    use {yinz_types::data::ContextMenuContext, yinz_types::data::ContextMenuItem};

    let temp_folder = tempdir().unwrap();
    let plugin_host_folder = PathBuf::from(temp_folder.path());
    let (plugin_thread_sender, screen_receiver, teardown) =
        owned_default(Some(plugin_host_folder), None);
    let log = teardown.screen_log(screen_receiver);
    let client_id = ClientId::new(1);

    let reloaded = ContextMenu::from_items(vec![ContextMenuItem::new(
        "Only this",
        vec![Action::CloseFocus],
    )]);
    let _ = plugin_thread_sender.send(PluginInstruction::Reconfigure {
        plugin_aliases: Default::default(),
        client_id,
        keybinds: None,
        default_mode: None,
        default_shell: None,
        layout_dir: None,
        user_plugin_dir: None,
        site_plugin_dir: None,
        // No hook bound, so the answer comes straight out of the configuration below. That is also
        // what proves the hooks were replaced: the default binds the shipped hook to this point.
        hooks: Hooks::from_data(Default::default()),
        context_menu: reloaded.clone(),
        was_written_to_disk: false,
    });
    let expected_request = ContextMenuRequestId::new(7);
    // A previous reply may already be in the log when the new request is sent.
    for request_id in [ContextMenuRequestId::new(6), expected_request] {
        plugin_thread_sender
            .send(PluginInstruction::RequestContextMenu {
                context: Box::new(ContextMenuContext {
                    request_id,
                    client_id,
                    ..Default::default()
                }),
                client_id,
            })
            .unwrap();
    }

    let answer = observed!(
        teardown,
        log.wait("reloaded context menu", |events| {
            events
                .iter()
                .find(|event| {
                    matches!(event, ScreenInstruction::SetContextMenu { request_id, .. }
                        if *request_id == expected_request)
                })
                .cloned()
        })
    );
    teardown.finish();

    match answer {
        ScreenInstruction::SetContextMenu {
            request_id,
            items,
            plugin_id,
            ..
        } => {
            assert_eq!(request_id, expected_request);
            assert_eq!(plugin_id, None, "nobody answered but the configuration");
            assert_eq!(
                items.iter().map(|item| &item.label).collect::<Vec<_>>(),
                vec!["Only this"],
                "the reloaded menu, not the one the session started with"
            );
        },
        other => panic!("expected a menu, got: {other:?}"),
    }
}

/// A non-shared hook has one instance per client. Client 2 here is never registered via
/// `AddClient`, so none of `PluginBridge`'s own proactive per-client provisioning (on plugin load,
/// on a client connecting) ever runs for it - the only way it can get answered is if
/// `request_context_menu` notices it has no owned instance and loads one itself. Before the fix,
/// `plugin_ids` being non-empty (client 1's instance) was enough to skip loading anything, the
/// event landed on client 1's instance tagged with client 2's id, and
/// `message_is_directed_at_plugin` dropped it as a mismatch - so client 2's request produced no
/// second load at all.
#[test]
#[serial(plugin_tests)]
pub fn a_second_clients_context_menu_request_loads_its_own_hook_instance() {
    use std::collections::BTreeMap;
    use yinz_types::data::ContextMenuContext;
    use {yinz_types::input::hooks::HookPoint, yinz_types::input::hooks::Hooks};

    let temp_folder = tempdir().unwrap();
    let fixture = external_fixture(temp_folder.path(), &[PermissionType::ReadApplicationState]);
    let plugin_host_folder = PathBuf::from(temp_folder.path());
    let (plugin_thread_sender, screen_receiver, teardown) =
        owned_default(Some(plugin_host_folder), None);

    let log = teardown.screen_log(screen_receiver);
    let hook_plugin = RunPluginOrAlias::RunPlugin(
        yinz_runtime::plugin_location::run_plugin_from_url(&format!("file:{}", fixture.display()))
            .unwrap(),
    );
    let _ = plugin_thread_sender.send(PluginInstruction::Reconfigure {
        plugin_aliases: Default::default(),
        client_id: crate::ClientId::new(1),
        keybinds: None,
        default_mode: None,
        default_shell: None,
        layout_dir: None,
        user_plugin_dir: None,
        site_plugin_dir: None,
        hooks: Hooks::from_data(BTreeMap::from([(HookPoint::ContextMenu, hook_plugin)])),
        context_menu: Default::default(),
        was_written_to_disk: false,
    });
    let _ = plugin_thread_sender.send(PluginInstruction::AddClient(crate::ClientId::new(1)));

    let _ = plugin_thread_sender.send(PluginInstruction::RequestContextMenu {
        context: Box::new(ContextMenuContext {
            request_id: ContextMenuRequestId::new(1),
            client_id: ClientId::new(1),
            ..Default::default()
        }),
        client_id: crate::ClientId::new(1),
    });

    let deadline = teardown.deadline;
    let query = || {
        let (reply, receive) = std::sync::mpsc::channel();
        plugin_thread_sender
            .send(PluginInstruction::PluginRequest {
                request: yinz_types::cli::PluginRequest {
                    operation: yinz_types::cli::PluginOperation::List,
                    target: None,
                    configuration: None,
                    fallback: None,
                    candidates: vec![],
                    caller: None,
                },
                client_id: ClientId::new(1),
                reply,
            })
            .unwrap();
        receive
            .recv_timeout(deadline.saturating_duration_since(std::time::Instant::now()))
            .map_err(|e| format!("plugin list: {e}"))
    };
    let initial = observed!(teardown, query()).unwrap();
    assert_eq!(initial.plugins.len(), 1);
    let id = initial.plugins[0].id;
    plugin_thread_sender
        .send(PluginInstruction::AddClient(ClientId::new(2)))
        .unwrap();
    plugin_thread_sender
        .send(PluginInstruction::RequestContextMenu {
            context: Box::new(ContextMenuContext {
                request_id: ContextMenuRequestId::new(2),
                client_id: ClientId::new(2),
                ..Default::default()
            }),
            client_id: ClientId::new(2),
        })
        .unwrap();
    loop {
        let status = observed!(teardown, query()).unwrap();
        assert_eq!(status.plugins.len(), 1, "hooks share one session identity");
        assert_eq!(status.plugins[0].id, id);
        if status.plugins[0].clients == [ClientId::new(1), ClientId::new(2)] {
            break;
        }
        if std::time::Instant::now() >= deadline {
            teardown.fail(format!("missing context menu clients: {status:?}"))
        }
        std::thread::yield_now();
    }
    teardown.finish();
    assert_eq!(
        log.lock()
            .iter()
            .filter(|event| matches!(event, ScreenInstruction::AddPlugin(..)))
            .count(),
        1
    );
}

/// A shared hook runs as one instance for the whole session, which every client can reach - but
/// only once it exists. Before the fix, `shared true` alone was taken as proof of an instance:
/// the load below was skipped, the dispatch that follows it had no instance to address, and every
/// right-click in the session was left to fall back on its timeout.
#[test]
#[serial(plugin_tests)]
pub fn a_shared_context_menu_hook_is_loaded_on_the_first_request() {
    use std::collections::BTreeMap;
    use yinz_types::data::ContextMenuContext;
    use {yinz_types::input::hooks::HookPoint, yinz_types::input::hooks::Hooks};

    let temp_folder = tempdir().unwrap();
    let fixture = external_fixture(temp_folder.path(), &[PermissionType::ReadApplicationState]);
    let plugin_host_folder = PathBuf::from(temp_folder.path());
    let (plugin_thread_sender, screen_receiver, teardown) =
        owned_default(Some(plugin_host_folder), None);
    let log = teardown.screen_log(screen_receiver);

    let hook_plugin = RunPluginOrAlias::RunPlugin(
        yinz_runtime::plugin_location::run_plugin_from_url(&format!("file:{}", fixture.display()))
            .unwrap()
            .with_configuration(BTreeMap::from([("shared".to_owned(), "true".to_owned())])),
    );
    let _ = plugin_thread_sender.send(PluginInstruction::Reconfigure {
        plugin_aliases: Default::default(),
        client_id: crate::ClientId::new(1),
        keybinds: None,
        default_mode: None,
        default_shell: None,
        layout_dir: None,
        user_plugin_dir: None,
        site_plugin_dir: None,
        hooks: Hooks::from_data(BTreeMap::from([(HookPoint::ContextMenu, hook_plugin)])),
        context_menu: Default::default(),
        was_written_to_disk: false,
    });
    let _ = plugin_thread_sender.send(PluginInstruction::AddClient(crate::ClientId::new(1)));

    let _ = plugin_thread_sender.send(PluginInstruction::RequestContextMenu {
        context: Box::new(ContextMenuContext {
            request_id: ContextMenuRequestId::new(1),
            client_id: ClientId::new(1),
            ..Default::default()
        }),
        client_id: crate::ClientId::new(1),
    });

    observed!(
        teardown,
        log.seen("AddPlugin", 1, |i| matches!(
            i,
            ScreenInstruction::AddPlugin(..)
        ))
    );
    teardown.finish();
    let plugin_ids_loaded: std::collections::HashSet<_> = log
        .lock()
        .iter()
        .filter_map(|i| match i {
            ScreenInstruction::AddPlugin(request) => Some(request.plugin_id),
            _ => None,
        })
        .collect();

    assert_eq!(
        plugin_ids_loaded.len(),
        1,
        "a shared hook nobody has loaded yet has to be loaded by the request that needs it, \
         got: {plugin_ids_loaded:?}"
    );
}

#[test]
#[serial(plugin_tests)]
pub fn running_list_shows_unloaded_hooks_without_their_configuration() {
    use yinz_types::cli::{PluginOperation, PluginRequest, PluginResponse};
    use yinz_types::input::hooks::{HookPoint, Hooks};
    use yinz_types::input::layout::PluginAlias;

    let temp_folder = tempdir().unwrap();
    let (plugin_thread_sender, screen_receiver, teardown) =
        owned_default(Some(temp_folder.path().to_owned()), None);
    let _log = teardown.screen_log(screen_receiver);
    let client_id = ClientId::new(1);
    let mut missing = RunPlugin {
        location: RunPluginLocation::File("/missing/policy/plugin.kdl".into()),
        ..Default::default()
    };
    missing.configuration.insert("token", "hunter2-secret");
    let _ = plugin_thread_sender.send(PluginInstruction::Reconfigure {
        plugin_aliases: Default::default(),
        client_id,
        keybinds: None,
        default_mode: None,
        default_shell: None,
        layout_dir: None,
        user_plugin_dir: None,
        site_plugin_dir: None,
        hooks: Hooks::from_data(BTreeMap::from([
            (HookPoint::AgentExit, RunPluginOrAlias::RunPlugin(missing)),
            (
                HookPoint::PaneExit,
                RunPluginOrAlias::Alias(PluginAlias::new("my-policy", &None, None)),
            ),
        ])),
        context_menu: Default::default(),
        was_written_to_disk: false,
    });
    let request = |operation, target: Option<&str>| -> PluginResponse {
        let (reply, response) = std::sync::mpsc::channel();
        let _ = plugin_thread_sender.send(PluginInstruction::PluginRequest {
            request: PluginRequest {
                operation,
                target: target.map(Into::into),
                configuration: None,
                fallback: None,
                candidates: vec![],
                caller: None,
            },
            client_id,
            reply,
        });
        response.recv_timeout(default_timeout()).unwrap().unwrap()
    };
    let list = request(PluginOperation::List, None);
    let inspect = request(PluginOperation::Inspect, Some("plugin_9000"));
    teardown.finish();

    assert_eq!(
        list.hooks,
        Some(BTreeMap::from([
            (
                "agent_exit".to_owned(),
                "file:/missing/policy/plugin.kdl".to_owned()
            ),
            ("pane_exit".to_owned(), "my-policy".to_owned()),
        ]))
    );
    assert!(
        !list
            .plugins
            .iter()
            .any(|plugin| plugin.location.contains("/missing/policy")),
        "{:?}",
        list.plugins
    );
    let json = serde_json::to_string(&list).unwrap();
    assert!(
        !json.contains("hunter2") && !json.contains("token"),
        "{json}"
    );
    assert_eq!(inspect.hooks, None);
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod registry {
    use super::*;
    use crate::{
        plugin_bridge::LoadingContext,
        plugin_process::{
            peer::registry::{selected, table},
            PluginProcess, Recipe,
        },
        PluginId,
    };
    use yinz_config::config::{Config, PluginRunners};
    use yinz_types::{
        input::hooks::Hooks,
        internal_ids::{AttachmentGeneration, NotificationId},
        notifications::{NotificationData, NotificationDelivery, NotificationSource},
    };
    const FIRST: ClientId = ClientId::for_attachment(1, AttachmentGeneration([1; 16]));
    const SECOND: ClientId = ClientId::for_attachment(2, AttachmentGeneration([2; 16]));

    struct Consumer {
        senders: ThreadSenders,
        probes: crossbeam::channel::Sender<runner_probe::Observe>,
    }
    struct Snapshot {
        context: LoadingContext,
        aliases: PluginAliases,
        hooks: Hooks,
        writes: usize,
        policy: Option<(PluginId, yinz_bus::plugins::PluginInstanceId, u64)>,
    }
    impl Consumer {
        fn start(hooks: Hooks, initial: PluginRunners) -> (Self, Owned<ServerInstruction>) {
            let (tx, rx) = crossbeam::channel::bounded(1);
            let (probes, receiver) = crossbeam::channel::unbounded();
            runner_probe::SETUP.set(Some(runner_probe::Probe {
                initial,
                receiver,
                senders: tx,
                first: FIRST,
            }));
            let services = owned_services(None, None, None, hooks, None, None, None, None);
            let senders = rx.recv_timeout(default_timeout()).unwrap();
            (Self { senders, probes }, services)
        }
        fn attach(&self, client: ClientId) {
            self.senders.session.register_attachment(client);
            self.senders
                .send_to_plugin(PluginInstruction::AddClient(client))
                .unwrap();
        }
        fn snapshot(&self, pause: Option<crossbeam::channel::Receiver<()>>) -> Snapshot {
            let (tx, rx) = crossbeam::channel::bounded(1);
            self.probes
                .send(Box::new(move |bridge, hooks, policy, writes| {
                    let context = LoadingContext::new(
                        bridge,
                        None,
                        crate::test_env::test_env().plugin_config,
                        PluginId::new(9000),
                        ClientId::NONE,
                        None,
                        Size::default(),
                    )
                    .unwrap();
                    let policy = policy.and_then(|id| {
                        let running = bridge
                            .plugin_map
                            .lock()
                            .unwrap()
                            .get_running_plugin(id, None)?;
                        let (instance, generation) = {
                            let p = running.lock().unwrap();
                            (p.instance_id, p.generation()?)
                        };
                        assert!(bridge
                            .plugin_map
                            .lock()
                            .unwrap()
                            .contains_generation(id, generation));
                        Some((id, instance, generation))
                    });
                    let aliases = bridge.plugin_aliases.lock().unwrap().clone();
                    tx.send(Snapshot {
                        context,
                        aliases,
                        hooks: hooks.clone(),
                        writes,
                        policy,
                    })
                    .unwrap();
                    if let Some(gate) = pause {
                        gate.recv_timeout(default_timeout()).unwrap();
                    }
                }))
                .unwrap();
            let (reply, _) = std::sync::mpsc::channel();
            self.senders
                .send_to_plugin(PluginInstruction::PluginRequest {
                    request: yinz_types::cli::PluginRequest {
                        operation: yinz_types::cli::PluginOperation::List,
                        target: None,
                        configuration: None,
                        fallback: None,
                        candidates: vec![],
                        caller: None,
                    },
                    client_id: ClientId::NONE,
                    reply,
                })
                .unwrap();
            rx.recv_timeout(default_timeout()).unwrap()
        }
        fn change(&self, client: ClientId, before: &Config, after: &Config) {
            if before.plugin_runners != after.plugin_runners {
                self.senders
                    .replace_plugin_runners(&after.plugin_runners)
                    .unwrap();
            }
            let changes = before
                .client_settings_changed(after)
                .then(|| (client, after.clone()))
                .into_iter()
                .collect();
            self.senders.reconfigure_threads(changes, None, None, false);
        }
    }

    fn mode(snapshot: &Snapshot, root: &std::path::Path) -> Option<std::ffi::OsString> {
        let spec = selected(&snapshot.context.registry, root).ok()?;
        let Recipe::Command { args, .. } = spec.recipe else {
            panic!()
        };
        Some(args[0].clone())
    }

    #[test]
    #[serial(plugin_tests)]
    fn plugin_runners_reload_after_detach() {
        let dir = tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let peer = PathBuf::from(std::env::var_os("YINZ_TEST_V1_RUNNER").unwrap());
        let a = table(&peer, "registry-A", None);
        let b = table(&peer, "registry-B", None);
        let (consumer, (_sender, server, screen, teardown)) =
            Consumer::start(Hooks::default(), a.0);
        teardown.server_log(server);
        let _screen = teardown.screen_log(screen);
        consumer.attach(FIRST);
        let queued = consumer.snapshot(None);
        let _direct = rv::direct();
        let launch = |snapshot: &Snapshot| {
            let mut env = crate::test_env::test_env();
            env.plugin_config
                .initial_userspace_configuration
                .insert("shared", "true");
            PluginProcess::start(
                selected(&snapshot.context.registry, &root).unwrap(),
                env,
                Default::default(),
            )
            .unwrap()
        };
        let mut running = launch(&queued);
        let generation = running.generation();
        for (owner, next, expected) in [
            (FIRST, b.0, Some("registry-B")),
            (
                ClientId::for_attachment(1, AttachmentGeneration([3; 16])),
                Default::default(),
                None,
            ),
        ] {
            if owner != FIRST {
                consumer.attach(owner);
            }
            let (release, gate) = crossbeam::channel::bounded(1);
            let previous = consumer.snapshot(Some(gate));
            assert!(consumer.senders.session.owns_attachment(owner));
            consumer.senders.replace_plugin_runners(&next).unwrap();
            let stale=Config::from_kdl("plugins { stale location=\"file:/stale/plugin.kdl\"; }\nhooks { agent_exit \"file:/stale/plugin.kdl\"; }\nkeybinds { normal { bind \"Ctrl a\" { Quit; }; }; }",None).unwrap();
            // Isolate the attachment-guarded instruction. A disk reload also sends
            // DetectPluginConfigChanges, a separate session-wide alias publication.
            consumer
                .senders
                .send_to_plugin(PluginInstruction::Reconfigure {
                    plugin_aliases: stale.plugins,
                    client_id: owner,
                    keybinds: Some(stale.keybinds),
                    default_mode: None,
                    default_shell: None,
                    layout_dir: None,
                    user_plugin_dir: None,
                    site_plugin_dir: None,
                    hooks: stale.hooks,
                    context_menu: stale.context_menu,
                    was_written_to_disk: true,
                })
                .unwrap();
            consumer
                .senders
                .send_to_plugin(PluginInstruction::ConfigWritten(owner))
                .unwrap();
            consumer.senders.session.retire_attachment(owner);
            consumer
                .senders
                .send_to_plugin(PluginInstruction::RemoveClient(owner))
                .unwrap();
            release.send(()).unwrap();
            let now = consumer.snapshot(None);
            assert_eq!(now.writes, previous.writes);
            assert_eq!(now.aliases, previous.aliases);
            assert_eq!(now.hooks, previous.hooks);
            assert_eq!(now.context.keybinds, previous.context.keybinds);
            assert_eq!(mode(&queued, &root).unwrap(), "registry-A");
            assert_eq!(mode(&now, &root), expected.map(Into::into));
            if expected.is_some() {
                let mut replacement = launch(&now);
                assert!(replacement.tick().unwrap());
                replacement.dispose_with_cleanup(false);
            }
            assert_eq!(running.generation(), generation);
            assert!(running.tick().unwrap());
        }
        consumer
            .senders
            .send_to_plugin(PluginInstruction::ConfigWritten(ClientId::NONE))
            .unwrap();
        assert_eq!(consumer.snapshot(None).writes, 1);
        running.dispose_with_cleanup(false);
        drop((running, queued, _direct));
        drop(consumer);
        teardown.finish();
    }

    #[test]
    #[serial(plugin_tests)]
    fn plugin_runners_policy_survives_runner_only_change() {
        let dir = tempdir().unwrap();
        let path = yinz_test_support::stage_sdk_peer(dir.path(), "policy", "").join("plugin.kdl");
        let mut second = Config::from_kdl(
            &format!("hooks {{ notification \"file:{}\"; }}", path.display()),
            None,
        )
        .unwrap();
        second.plugin_runners = table(&path, "registry-A", None).0;
        let (consumer, (_sender, server, screen, teardown)) =
            Consumer::start(second.hooks.clone(), second.plugin_runners.clone());
        teardown.server_log(server);
        let log = teardown.screen_log(screen);
        consumer.attach(FIRST);
        consumer.attach(SECOND);
        let assignments = |events: &[ScreenInstruction]| {
            events
                .iter()
                .filter_map(|i| match i {
                    ScreenInstruction::NotificationPolicy(p, _) => Some(*p),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        let initial = log
            .wait("initial policy", |events| {
                assignments(events).first().copied().flatten()
            })
            .unwrap();
        let first = Config::from_kdl(
            "plugins { extra location=\"file:/extra/plugin.kdl\"; }",
            Some(second.clone()),
        )
        .unwrap();
        assert!(!second.plugins.aliases.contains_key("extra"));
        consumer.change(FIRST, &second, &first);
        let policy = log
            .wait("intentional policy replacement", |events| {
                assignments(events)
                    .last()
                    .copied()
                    .flatten()
                    .filter(|id| *id != initial)
            })
            .unwrap();
        let ask = |number| {
            let id = NotificationId::new(number);
            consumer
                .senders
                .send_to_plugin(PluginInstruction::Update(vec![(
                    Some(policy),
                    None,
                    Event::NotificationRequested(NotificationData {
                        id,
                        received_at_unix_ms: Default::default(),
                        source: NotificationSource::Toast,
                        pane_id: None,
                        plugin_id: None,
                        title: "fixture".into(),
                        body: "fresh".into(),
                        delivery: NotificationDelivery::Toast,
                    }),
                )]))
                .unwrap();
            log.wait("policy response",|events|{
                let instance=events.iter().find_map(|e|match e{ScreenInstruction::BindNotificationRequest{id:i,plugin_id,instance_id} if *i==id && *plugin_id==policy=>Some(*instance_id),_=>None})?;
                events.iter().any(|e|matches!(e,ScreenInstruction::ResolveNotification{id:i,plugin_id,instance_id,..} if *i==id && *plugin_id==policy && *instance_id==instance)).then_some(instance)
            }).unwrap()
        };
        let instance = ask(1);
        let previous = consumer.snapshot(None);
        assert_eq!(previous.aliases, first.plugins);
        let (assigned, live, _) = previous.policy.unwrap();
        assert_eq!((assigned, live), (policy, instance));
        let boundary = assignments(&log.lock());
        for (n, program) in [(2, Some("registry-B")), (3, None)] {
            let mut after = second.clone();
            after.plugin_runners = program.map(|p| table(&path, p, None).0).unwrap_or_default();
            assert!(
                consumer.senders.session.owns_attachment(FIRST)
                    && consumer.senders.session.owns_attachment(SECOND)
            );
            consumer.change(SECOND, &second, &after);
            let next = consumer.snapshot(None);
            assert_eq!(next.policy, previous.policy);
            assert_eq!(next.aliases, first.plugins);
            assert_eq!(next.hooks, first.hooks);
            assert_eq!(mode(&previous, dir.path()).unwrap(), "registry-A");
            assert_eq!(mode(&next, dir.path()), program.map(Into::into));
            assert_eq!(ask(n), instance);
            assert_eq!(assignments(&log.lock()), boundary);
            second = after;
        }
        let mut disabled = second.clone();
        disabled.hooks = Hooks::default();
        consumer.change(SECOND, &second, &disabled);
        log.wait("policy unassigned", |events| {
            (assignments(events).last() == Some(&None)).then_some(())
        })
        .unwrap();
        drop((previous, consumer));
        teardown.finish();
    }
}
