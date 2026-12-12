use super::*;
use yinz_types::internal_ids::TabId;

#[test]
#[serial(plugin_tests)]
pub fn reload_plugin_plugin_command() {
    let temp_folder = tempdir().unwrap(); // placed explicitly in the test scope because its
                                          // destructor removes the directory
    let plugin_host_folder = PathBuf::from(temp_folder.path());
    let cache_path = plugin_host_folder.join("permissions_test.kdl");
    let (plugin_thread_sender, screen_receiver, teardown) =
        owned_default(Some(plugin_host_folder), None);
    let plugin_should_float = Some(false);
    let plugin_title = Some("test_plugin".to_owned());
    let run_plugin = RunPluginOrAlias::RunPlugin(RunPlugin {
        _allow_exec_host_cmd: false,
        location: RunPluginLocation::File(PathBuf::from(&*PLUGIN_FIXTURE)),
        configuration: Default::default(),
        ..Default::default()
    });
    let tab_index = 1;
    let client_id = ClientId::new(1);
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let received_screen_instructions = teardown.grant(
        screen_receiver,
        cache_path,
        &plugin_thread_sender,
        PermissionType::ChangeApplicationState,
    );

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
    observed!(teardown, received_screen_instructions.permissions());
    let _ = plugin_thread_sender.send(PluginInstruction::Update(vec![(
        None,
        Some(client_id),
        Event::Key(KeyWithModifier::new(BareKey::Char('w')).with_alt_modifier()), // this triggers the enent in the fixture plugin
    )]));
    observed!(
        teardown,
        received_screen_instructions.seen("RequestStateUpdateForPlugins", 2, |e| matches!(
            e,
            ScreenInstruction::RequestStateUpdateForPlugins
        ))
    );
    teardown.finish();
    let request_state_update_requests = received_screen_instructions
        .lock()
        .iter()
        .filter(|i| matches!(i, ScreenInstruction::RequestStateUpdateForPlugins))
        .count();
    assert_eq!(request_state_update_requests, 2);
}

#[test]
#[serial(plugin_tests)]
pub fn load_new_plugin_plugin_command() {
    let temp_folder = tempdir().unwrap(); // placed explicitly in the test scope because its
                                          // destructor removes the directory
    let plugin_host_folder = PathBuf::from(temp_folder.path());
    let cache_path = plugin_host_folder.join("permissions_test.kdl");
    let (plugin_thread_sender, screen_receiver, teardown) =
        owned_default(Some(plugin_host_folder), None);
    let plugin_should_float = Some(false);
    let plugin_title = Some("test_plugin".to_owned());
    let run_plugin = RunPluginOrAlias::RunPlugin(RunPlugin {
        _allow_exec_host_cmd: false,
        location: RunPluginLocation::File(PathBuf::from(&*PLUGIN_FIXTURE)),
        configuration: Default::default(),
        ..Default::default()
    });
    let tab_index = 1;
    let client_id = ClientId::new(1);
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let received_screen_instructions =
        teardown.answers(screen_receiver, cache_path, &plugin_thread_sender, |_| {
            PermissionStatus::Granted
        });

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
    observed!(teardown, received_screen_instructions.permissions());
    let _ = plugin_thread_sender.send(PluginInstruction::Update(vec![(
        None,
        Some(client_id),
        Event::Key(KeyWithModifier::new(BareKey::Char('x')).with_alt_modifier()), // this triggers the enent in the fixture plugin
    )]));
    observed!(teardown, received_screen_instructions.render("Key"));
    teardown.finish();
    let request_state_update_requests = received_screen_instructions
        .lock()
        .iter()
        .filter(|i| matches!(i, ScreenInstruction::RequestStateUpdateForPlugins))
        .count();
    assert_eq!(
        request_state_update_requests, 1,
        "a background start reuses the loaded identity"
    );
}

#[test]
#[serial(plugin_tests)]
pub fn rebind_keys_plugin_command() {
    let temp_folder = tempdir().unwrap(); // placed explicitly in the test scope because its
                                          // destructor removes the directory
    let plugin_host_folder = PathBuf::from(temp_folder.path());
    let cache_path = plugin_host_folder.join("permissions_test.kdl");
    let (plugin_thread_sender, server_receiver, screen_receiver, teardown) =
        owned_server(Some(plugin_host_folder), None);
    let plugin_should_float = Some(false);
    let plugin_title = Some("test_plugin".to_owned());
    let run_plugin = RunPluginOrAlias::RunPlugin(RunPlugin {
        _allow_exec_host_cmd: false,
        location: RunPluginLocation::File(PathBuf::from(&*PLUGIN_FIXTURE)),
        configuration: Default::default(),
        ..Default::default()
    });
    let tab_index = 1;
    let client_id = ClientId::new(1);
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let received_screen_instructions =
        teardown.answers(screen_receiver, cache_path, &plugin_thread_sender, |_| {
            PermissionStatus::Granted
        });
    let received_server_instruction = teardown.server_log(server_receiver);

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
        received_screen_instructions.render("Rows: 20, Cols: 121")
    );

    let _ = plugin_thread_sender.send(PluginInstruction::Update(vec![(
        None,
        Some(client_id),
        Event::Key(KeyWithModifier::new(BareKey::Char('y')).with_alt_modifier()), // this triggers the enent in the fixture plugin
    )]));
    let rebind_event = observed!(
        teardown,
        received_server_instruction.wait(
            "the fixture's key rebinding reaches the server",
            |instructions| {
                instructions
                    .iter()
                    .find_map(|instruction| match instruction {
                        ServerInstruction::RebindKeys { client_id: id, .. } if *id == client_id => {
                            Some(Some(instruction.clone()))
                        },
                        _ => None,
                    })
            },
        )
    );
    teardown.finish();
    assert_snapshot!(format!("{:#?}", rebind_event));
}

#[test]
#[serial(plugin_tests)]
pub fn list_clients_plugin_command() {
    let temp_folder = tempdir().unwrap(); // placed explicitly in the test scope because its
                                          // destructor removes the directory
    let plugin_host_folder = PathBuf::from(temp_folder.path());
    let cache_path = plugin_host_folder.join("permissions_test.kdl");
    let (plugin_thread_sender, screen_receiver, teardown) =
        owned_default(Some(plugin_host_folder), None);
    let plugin_should_float = Some(false);
    let plugin_title = Some("test_plugin".to_owned());
    let run_plugin = RunPluginOrAlias::RunPlugin(RunPlugin {
        _allow_exec_host_cmd: false,
        location: RunPluginLocation::File(PathBuf::from(&*PLUGIN_FIXTURE)),
        configuration: Default::default(),
        ..Default::default()
    });
    let tab_index = 1;
    let client_id = ClientId::new(1);
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let received_screen_instructions = teardown.grant(
        screen_receiver,
        cache_path,
        &plugin_thread_sender,
        PermissionType::ChangeApplicationState,
    );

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
    observed!(teardown, received_screen_instructions.permissions());
    let checkpoint = received_screen_instructions.lock().len();
    let _ = plugin_thread_sender.send(PluginInstruction::Update(vec![(
        None,
        Some(client_id),
        Event::Key(KeyWithModifier::new(BareKey::Char('z')).with_alt_modifier()), // this triggers the enent in the fixture plugin
    )]));
    observed!(
        teardown,
        received_screen_instructions.seen_since(
            checkpoint,
            "ListClientsToPlugin",
            1,
            |e| matches!(e, ScreenInstruction::ListClientsToPlugin(..))
        )
    );
    teardown.finish();
    let list_clients_instruction = received_screen_instructions
        .lock()
        .iter()
        .find_map(|i| {
            if let ScreenInstruction::ListClientsToPlugin(..) = i {
                Some(i.clone())
            } else {
                None
            }
        })
        .unwrap();
    assert_snapshot!(format!("{:#?}", list_clients_instruction));
}

#[test]
#[serial(plugin_tests)]
pub fn before_close_plugin_event() {
    let temp_folder = tempdir().unwrap(); // placed explicitly in the test scope because its
                                          // destructor removes the directory
    let plugin_host_folder = PathBuf::from(temp_folder.path());
    let cache_path = plugin_host_folder.join("permissions_test.kdl");
    let (plugin_thread_sender, screen_receiver, teardown) =
        owned_default(Some(plugin_host_folder), None);
    let plugin_should_float = Some(false);
    let plugin_title = Some("test_plugin".to_owned());
    let run_plugin = RunPluginOrAlias::RunPlugin(RunPlugin {
        _allow_exec_host_cmd: false,
        location: RunPluginLocation::File(PathBuf::from(&*PLUGIN_FIXTURE)),
        configuration: Default::default(),
        ..Default::default()
    });
    let tab_index = 1;
    let client_id = ClientId::new(1);
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let received_screen_instructions = teardown.grant(
        screen_receiver,
        cache_path,
        &plugin_thread_sender,
        PermissionType::ChangeApplicationState,
    );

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
    observed!(teardown, received_screen_instructions.permissions());
    observed!(
        teardown,
        received_screen_instructions.render("Received events:")
    );
    // here we send an unload to plugin id 0 (the first plugin id, presumably this plugin)
    // so that its BeforeClose Event will be triggered and it will send a
    // HighlightAndUnhighlightPanes
    // instruction which we can assert below
    let checkpoint = received_screen_instructions.lock().len();
    let _ = plugin_thread_sender.send(PluginInstruction::Unload(crate::PluginId::new(0)));
    observed!(
        teardown,
        received_screen_instructions.seen_since(
            checkpoint,
            "HighlightAndUnhighlightPanes",
            1,
            |e| matches!(e, ScreenInstruction::HighlightAndUnhighlightPanes(..))
        )
    );
    teardown.finish();
    let sent_instruction = received_screen_instructions
        .lock()
        .iter()
        .find_map(|i| {
            if let ScreenInstruction::HighlightAndUnhighlightPanes(..) = i {
                Some(i.clone())
            } else {
                None
            }
        })
        .unwrap();
    assert_snapshot!(format!("{:#?}", sent_instruction));
}

#[test]
#[serial(plugin_tests)]
pub fn show_cursor_plugin_command() {
    let temp_folder = tempdir().unwrap(); // placed explicitly in the test scope because its
                                          // destructor removes the directory
    let plugin_host_folder = PathBuf::from(temp_folder.path());
    let cache_path = plugin_host_folder.join("permissions_test.kdl");
    let (plugin_thread_sender, screen_receiver, teardown) =
        owned_default(Some(plugin_host_folder), None);
    let plugin_should_float = Some(false);
    let plugin_title = Some("test_plugin".to_owned());
    let run_plugin = RunPluginOrAlias::RunPlugin(RunPlugin {
        _allow_exec_host_cmd: false,
        location: RunPluginLocation::File(PathBuf::from(&*PLUGIN_FIXTURE)),
        configuration: Default::default(),
        ..Default::default()
    });
    let tab_index = 1;
    let client_id = ClientId::new(1);
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let received_screen_instructions = teardown.grant(
        screen_receiver,
        cache_path,
        &plugin_thread_sender,
        PermissionType::ChangeApplicationState,
    );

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

    observed!(teardown, received_screen_instructions.permissions());

    let checkpoint = received_screen_instructions.lock().len();
    let _ = plugin_thread_sender.send(PluginInstruction::Update(vec![(
        None,
        Some(client_id),
        Event::Key(KeyWithModifier::new(BareKey::Char('a')).with_super_modifier()),
    )]));

    observed!(
        teardown,
        received_screen_instructions.seen_since(checkpoint, "ShowPluginCursor", 1, |e| matches!(
            e,
            ScreenInstruction::ShowPluginCursor(..)
        ))
    );
    teardown.finish();

    let show_cursor_instruction = received_screen_instructions.lock().iter().find_map(|i| {
        if let ScreenInstruction::ShowPluginCursor(plugin_id, client_id, cursor_position) = i {
            Some((*plugin_id, *client_id, *cursor_position))
        } else {
            None
        }
    });

    assert_snapshot!(format!("{:#?}", show_cursor_instruction));
}

#[test]
#[serial(plugin_tests)]
pub fn hide_cursor_plugin_command() {
    let temp_folder = tempdir().unwrap(); // placed explicitly in the test scope because its
                                          // destructor removes the directory
    let plugin_host_folder = PathBuf::from(temp_folder.path());
    let cache_path = plugin_host_folder.join("permissions_test.kdl");
    let (plugin_thread_sender, screen_receiver, teardown) =
        owned_default(Some(plugin_host_folder), None);
    let plugin_should_float = Some(false);
    let plugin_title = Some("test_plugin".to_owned());
    let run_plugin = RunPluginOrAlias::RunPlugin(RunPlugin {
        _allow_exec_host_cmd: false,
        location: RunPluginLocation::File(PathBuf::from(&*PLUGIN_FIXTURE)),
        configuration: Default::default(),
        ..Default::default()
    });
    let tab_index = 1;
    let client_id = ClientId::new(1);
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let received_screen_instructions = teardown.grant(
        screen_receiver,
        cache_path,
        &plugin_thread_sender,
        PermissionType::ChangeApplicationState,
    );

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

    observed!(teardown, received_screen_instructions.permissions());

    let checkpoint = received_screen_instructions.lock().len();
    let _ = plugin_thread_sender.send(PluginInstruction::Update(vec![(
        None,
        Some(client_id),
        Event::Key(KeyWithModifier::new(BareKey::Char('b')).with_super_modifier()),
    )]));

    observed!(
        teardown,
        received_screen_instructions.seen_since(checkpoint, "ShowPluginCursor", 1, |e| matches!(
            e,
            ScreenInstruction::ShowPluginCursor(..)
        ))
    );
    teardown.finish();

    let hide_cursor_instruction = received_screen_instructions.lock().iter().find_map(|i| {
        if let ScreenInstruction::ShowPluginCursor(plugin_id, client_id, cursor_position) = i {
            Some((*plugin_id, *client_id, *cursor_position))
        } else {
            None
        }
    });

    assert_snapshot!(format!("{:#?}", hide_cursor_instruction));
}

#[test]
#[serial(plugin_tests)]
pub fn copy_to_clipboard_plugin_command() {
    let temp_folder = tempdir().unwrap(); // placed explicitly in the test scope because its
                                          // destructor removes the directory
    let plugin_host_folder = PathBuf::from(temp_folder.path());
    let cache_path = plugin_host_folder.join("permissions_test.kdl");
    let (plugin_thread_sender, screen_receiver, teardown) =
        owned_default(Some(plugin_host_folder), None);
    let plugin_should_float = Some(false);
    let plugin_title = Some("test_plugin".to_owned());
    let run_plugin = RunPluginOrAlias::RunPlugin(RunPlugin {
        _allow_exec_host_cmd: false,
        location: RunPluginLocation::File(PathBuf::from(&*PLUGIN_FIXTURE)),
        configuration: Default::default(),
        ..Default::default()
    });
    let tab_index = 1;
    let client_id = ClientId::new(1);
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let received_screen_instructions = teardown.grant(
        screen_receiver,
        cache_path,
        &plugin_thread_sender,
        PermissionType::WriteToClipboard,
    );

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

    observed!(teardown, received_screen_instructions.permissions());

    let checkpoint = received_screen_instructions.lock().len();
    let _ = plugin_thread_sender.send(PluginInstruction::Update(vec![(
        None,
        Some(client_id),
        Event::Key(KeyWithModifier::new(BareKey::Char('c')).with_super_modifier()),
    )]));

    observed!(
        teardown,
        received_screen_instructions.seen_since(
            checkpoint,
            "CopyTextToClipboard",
            1,
            |e| matches!(e, ScreenInstruction::CopyTextToClipboard(..))
        )
    );
    teardown.finish();

    let copy_instruction = received_screen_instructions.lock().iter().find_map(|i| {
        if let ScreenInstruction::CopyTextToClipboard(text, plugin_id) = i {
            Some((text.clone(), *plugin_id))
        } else {
            None
        }
    });

    assert_snapshot!(format!("{:#?}", copy_instruction));
}

#[test]
#[serial(plugin_tests)]
pub fn run_action_plugin_command() {
    let temp_folder = tempdir().unwrap(); // placed explicitly in the test scope because its
                                          // destructor removes the directory
    let plugin_host_folder = PathBuf::from(temp_folder.path());
    let cache_path = plugin_host_folder.join("permissions_test.kdl");
    let (plugin_thread_sender, screen_receiver, teardown) =
        owned_default(Some(plugin_host_folder), None);
    let plugin_should_float = Some(false);
    let plugin_title = Some("test_plugin".to_owned());
    let run_plugin = RunPluginOrAlias::RunPlugin(RunPlugin {
        _allow_exec_host_cmd: false,
        location: RunPluginLocation::File(PathBuf::from(&*PLUGIN_FIXTURE)),
        configuration: Default::default(),
        ..Default::default()
    });
    let tab_index = 1;
    let client_id = ClientId::new(1);
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let received_screen_instructions = teardown.grant(
        screen_receiver,
        cache_path,
        &plugin_thread_sender,
        PermissionType::RunActionsAsUser,
    );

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

    observed!(teardown, received_screen_instructions.permissions());

    let checkpoint = received_screen_instructions.lock().len();
    let _ = plugin_thread_sender.send(PluginInstruction::Update(vec![(
        None,
        Some(client_id),
        Event::Key(KeyWithModifier::new(BareKey::Char('d')).with_super_modifier()),
    )]));

    observed!(
        teardown,
        received_screen_instructions.seen_since(checkpoint, "MoveFocusLeft", 1, |e| matches!(
            e,
            ScreenInstruction::MoveFocusLeft(..)
        ))
    );
    teardown.finish();

    let move_focus_instruction = received_screen_instructions.lock().iter().find_map(|i| {
        if let ScreenInstruction::MoveFocusLeft(client_id, notification_end) = i {
            Some((*client_id, notification_end.clone()))
        } else {
            None
        }
    });

    assert_snapshot!(format!("{:#?}", move_focus_instruction));
}

#[test]
#[serial(plugin_tests)]
pub fn send_sigint_to_pane_id_plugin_command() {
    let temp_folder = tempdir().unwrap();
    let plugin_host_folder = PathBuf::from(temp_folder.path());
    let cache_path = plugin_host_folder.join("permissions_test.kdl");
    let (plugin_thread_sender, pty_receiver, screen_receiver, teardown) =
        owned_pty(Some(plugin_host_folder), None, None);

    let client_id = ClientId::new(1);

    let received_pty_instructions = teardown.pty_log(pty_receiver);

    let received_screen_instructions = teardown.grant(
        screen_receiver,
        cache_path,
        &plugin_thread_sender,
        PermissionType::ChangeApplicationState,
    );

    let plugin_should_float = Some(false);
    let plugin_title = Some("test_plugin".to_owned());
    let run_plugin = RunPluginOrAlias::RunPlugin(RunPlugin {
        _allow_exec_host_cmd: false,
        location: RunPluginLocation::File(PathBuf::from(&*PLUGIN_FIXTURE)),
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

    observed!(teardown, received_screen_instructions.permissions());

    let checkpoint = received_pty_instructions.lock().len();
    let _ = plugin_thread_sender.send(PluginInstruction::Update(vec![(
        None,
        Some(client_id),
        Event::Key(KeyWithModifier::new(BareKey::Char('e')).with_super_modifier()),
    )]));

    observed!(
        teardown,
        received_pty_instructions.seen_since(checkpoint, "SendSigintToPaneId", 1, |e| matches!(
            e,
            PtyInstruction::SendSigintToPaneId(..)
        ))
    );
    teardown.finish();

    let sigint_instruction = received_pty_instructions.lock().iter().find_map(|i| {
        if let PtyInstruction::SendSigintToPaneId(pane_id) = i {
            Some(*pane_id)
        } else {
            None
        }
    });

    assert_snapshot!(format!("{:#?}", sigint_instruction));
}

#[test]
#[serial(plugin_tests)]
pub fn send_sigkill_to_pane_id_plugin_command() {
    let temp_folder = tempdir().unwrap();
    let plugin_host_folder = PathBuf::from(temp_folder.path());
    let cache_path = plugin_host_folder.join("permissions_test.kdl");
    let (plugin_thread_sender, pty_receiver, screen_receiver, teardown) =
        owned_pty(Some(plugin_host_folder), None, None);

    let client_id = ClientId::new(1);

    let received_pty_instructions = teardown.pty_log(pty_receiver);

    let received_screen_instructions = teardown.grant(
        screen_receiver,
        cache_path,
        &plugin_thread_sender,
        PermissionType::ChangeApplicationState,
    );

    let plugin_should_float = Some(false);
    let plugin_title = Some("test_plugin".to_owned());
    let run_plugin = RunPluginOrAlias::RunPlugin(RunPlugin {
        _allow_exec_host_cmd: false,
        location: RunPluginLocation::File(PathBuf::from(&*PLUGIN_FIXTURE)),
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

    observed!(teardown, received_screen_instructions.permissions());

    let checkpoint = received_pty_instructions.lock().len();
    let _ = plugin_thread_sender.send(PluginInstruction::Update(vec![(
        None,
        Some(client_id),
        Event::Key(KeyWithModifier::new(BareKey::Char('f')).with_super_modifier()),
    )]));

    observed!(
        teardown,
        received_pty_instructions.seen_since(checkpoint, "SendSigkillToPaneId", 1, |e| matches!(
            e,
            PtyInstruction::SendSigkillToPaneId(..)
        ))
    );
    teardown.finish();

    let sigkill_instruction = received_pty_instructions.lock().iter().find_map(|i| {
        if let PtyInstruction::SendSigkillToPaneId(pane_id) = i {
            Some(*pane_id)
        } else {
            None
        }
    });

    assert_snapshot!(format!("{:#?}", sigkill_instruction));
}

#[test]
#[serial(plugin_tests)]
pub fn copy_to_clipboard_without_permission() {
    let temp_folder = tempdir().unwrap();
    let plugin_host_folder = PathBuf::from(temp_folder.path());
    let cache_path = plugin_host_folder.join("permissions_test.kdl");
    let (plugin_thread_sender, screen_receiver, teardown) =
        owned_default(Some(plugin_host_folder), None);

    let client_id = ClientId::new(1);

    // The permission is denied, so no CopyTextToClipboard may reach the screen.
    let received_screen_instructions =
        teardown.answers(screen_receiver, cache_path, &plugin_thread_sender, |_| {
            PermissionStatus::Denied
        });

    let plugin_should_float = Some(false);
    let plugin_title = Some("test_plugin".to_owned());
    let run_plugin = RunPluginOrAlias::RunPlugin(RunPlugin {
        _allow_exec_host_cmd: false,
        location: RunPluginLocation::File(PathBuf::from(&*PLUGIN_FIXTURE)),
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
    observed!(teardown, received_screen_instructions.permissions());

    let _ = plugin_thread_sender.send(PluginInstruction::Update(vec![(
        None,
        Some(client_id),
        Event::Key(KeyWithModifier::new(BareKey::Char('c')).with_super_modifier()),
    )]));

    // The key has been handled once the fixture prints it; a CopyTextToClipboard the host wrongly
    // sent while handling it went down the same channel before this frame did.
    observed!(
        teardown,
        received_screen_instructions.render(r#""bare_key":{"Char":"c"}"#)
    );

    // Everything the plugin thread will ever send has been sent once teardown has joined it, and
    // the observer returns when the last sender is gone.
    teardown.finish();

    let copy_instruction = received_screen_instructions.lock().iter().find_map(|i| {
        if let ScreenInstruction::CopyTextToClipboard(text, plugin_id) = i {
            Some((text.clone(), *plugin_id))
        } else {
            None
        }
    });

    // Should be None because permission was denied
    assert_snapshot!(format!("{:#?}", copy_instruction));
}

#[test]
#[serial(plugin_tests)]
pub fn run_action_without_permission() {
    let temp_folder = tempdir().unwrap();
    let plugin_host_folder = PathBuf::from(temp_folder.path());
    let cache_path = plugin_host_folder.join("permissions_test.kdl");
    let (plugin_thread_sender, screen_receiver, teardown) =
        owned_default(Some(plugin_host_folder), None);

    let client_id = ClientId::new(1);

    // The permission is denied, so the action may not be routed: no MoveFocusLeft.
    let received_screen_instructions =
        teardown.answers(screen_receiver, cache_path, &plugin_thread_sender, |_| {
            PermissionStatus::Denied
        });

    let plugin_should_float = Some(false);
    let plugin_title = Some("test_plugin".to_owned());
    let run_plugin = RunPluginOrAlias::RunPlugin(RunPlugin {
        _allow_exec_host_cmd: false,
        location: RunPluginLocation::File(PathBuf::from(&*PLUGIN_FIXTURE)),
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
    observed!(teardown, received_screen_instructions.permissions());

    let _ = plugin_thread_sender.send(PluginInstruction::Update(vec![(
        None,
        Some(client_id),
        Event::Key(KeyWithModifier::new(BareKey::Char('d')).with_super_modifier()),
    )]));

    // Proves the key was handled. `run_action` routes on a thread of its own, so a wrongly
    // permitted MoveFocusLeft is not ordered before this frame - it is caught by the observer
    // outliving that thread instead.
    observed!(
        teardown,
        received_screen_instructions.render(r#""bare_key":{"Char":"d"}"#)
    );

    // Everything the plugin thread will ever send has been sent once teardown has joined it, and
    // the observer returns when the last sender is gone.
    teardown.finish();

    let move_focus_instruction = received_screen_instructions.lock().iter().find_map(|i| {
        if let ScreenInstruction::MoveFocusLeft(client_id, notification_end) = i {
            Some((*client_id, notification_end.clone()))
        } else {
            None
        }
    });

    // Should be None because permission was denied
    assert_snapshot!(format!("{:#?}", move_focus_instruction));
}

#[test]
#[serial(plugin_tests)]
fn clipboard_history_instruction_persists_without_loaded_plugins() {
    use yinz_bus::plugins::ClipboardHistoryEntry;
    use yinz_storage::data_access::DataAccess;
    use yinz_types::plugin_data::{DataValue, FetchRequest};

    let dir = tempdir().unwrap();
    let data = DataAccess::sqlite(dir.path());
    let (sender, server, screen, teardown) = owned_services(
        None,
        None,
        None,
        Default::default(),
        None,
        Some(data.clone()),
        Some(dir.path().to_owned()),
        None,
    );
    teardown.server_log(server);
    teardown.screen_log(screen);
    for _ in 0..2 {
        sender
            .send(PluginInstruction::RecordClipboard(ClipboardHistoryEntry {
                content: "clipboard\0text".into(),
                copied_at_ms: 42,
                host_id: "test-host".into(),
                yinz_session_name: "copy-time-session".into(),
                destination: yinz_types::data::CopyDestination::Primary,
            }))
            .unwrap();
    }
    // Exit follows both submissions on the same channel and joins the plugin thread.
    teardown.finish();
    let rows = data
        .plugin_data()
        .fetch(
            project_data::store::SHARED,
            &FetchRequest::entity("clipboard_history"),
        )
        .unwrap();
    assert_eq!(rows.rows.len(), 2);
    for row in &rows.rows {
        assert_eq!(
            rows.get(row, "content"),
            Some(&DataValue::Blob(b"clipboard\0text".to_vec()))
        );
        assert_eq!(
            rows.get(row, "destination"),
            Some(&DataValue::Text("primary".into()))
        );
        assert_eq!(
            rows.get(row, "yinz_session_name"),
            Some(&DataValue::Text("copy-time-session".into()))
        );
    }
}

#[test]
#[serial(plugin_tests)]
fn clipboard_history_contention_does_not_block_data_requests_or_input_barriers() {
    use yinz_bus::plugins::ClipboardHistoryEntry;
    use yinz_bus::route::NotificationEnd;
    use yinz_types::cli::DataRequest;
    use yinz_types::plugin_data::{DataValue, FetchRequest, WatchMode};

    let dir = tempdir().unwrap();
    let data = DataAccess::sqlite(dir.path());
    data.plugin_data()
        .define_entity(
            project_data::store::SHARED,
            "yinz:clipboard-history",
            &project_data::store::clipboard_history_def(),
            false,
        )
        .unwrap();
    let watch = data
        .plugin_data()
        .register_watch(
            project_data::store::SHARED,
            crate::PluginId::new(1),
            ClientId::new(1),
            FetchRequest::entity("clipboard_history"),
            WatchMode::Rows,
        )
        .unwrap();
    let (events, event_receiver) = channels::unbounded();
    let events = SenderWithContext::new(events);
    let (sender, server, screen, teardown) = owned_services(
        None,
        None,
        None,
        Default::default(),
        Some(events.clone()),
        Some(data.clone()),
        Some(dir.path().to_owned()),
        None,
    );
    teardown.server_log(server);
    teardown.screen_log(screen);
    let barrier = || {
        let (completion, answer) = tokio::sync::oneshot::channel();
        sender
            .send(PluginInstruction::InputBarrier(
                crate::PluginId::new(1),
                NotificationEnd::new(completion),
            ))
            .unwrap();
        answer
    };
    let runtime = yinz_bus::global_async_runtime::get_tokio_runtime();
    let deadline = teardown.deadline;
    observed!(
        teardown,
        runtime.block_on(async {
            tokio::time::timeout_at(deadline.into(), barrier())
                .await
                .map_err(|e| format!("initial input barrier: {e}"))
        })
    )
    .unwrap();

    let mut connection = rusqlite::Connection::open(dir.path().join("plugin-data.db")).unwrap();
    let transaction = connection
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .unwrap();
    sender
        .send(PluginInstruction::RecordClipboard(ClipboardHistoryEntry {
            content: "contended copy".into(),
            copied_at_ms: 42,
            host_id: "host".into(),
            yinz_session_name: "session".into(),
            destination: yinz_types::data::CopyDestination::System,
        }))
        .unwrap();
    // Exercise synchronous store reads before each barrier while the external write lock is held.
    // Keep submitting for a polling interval so the clipboard worker has time to start even if
    // dispatch wins the initial race. Two seconds is below SQLite's five-second busy timeout.
    let completion = runtime.block_on(async {
        tokio::time::timeout(
            std::time::Duration::from_secs(2)
                .min(deadline.saturating_duration_since(std::time::Instant::now())),
            async {
                let until = std::time::Instant::now()
                    + yinz_storage::plugin_data_store::DATA_WATCH_POLL_INTERVAL;
                loop {
                    let replies: Vec<_> = [
                        DataRequest::Catalog {
                            namespace: Some(project_data::store::SHARED.into()),
                        },
                        DataRequest::Fetch(
                            FetchRequest::entity("clipboard_history")
                                .in_namespace(project_data::store::SHARED),
                        ),
                    ]
                    .into_iter()
                    .map(|request| {
                        let (reply, answer) = std::sync::mpsc::channel();
                        sender
                            .send(PluginInstruction::DataRequest { request, reply })
                            .unwrap();
                        answer
                    })
                    .collect();
                    barrier().await.unwrap();
                    for reply in replies {
                        // The barrier follows both requests on the same dispatch queue.
                        reply.try_recv().unwrap().unwrap();
                    }
                    if std::time::Instant::now() >= until {
                        break;
                    }
                }
            },
        )
        .await
    });
    assert!(
        event_receiver.is_empty(),
        "clipboard persistence must remain pending until the external write lock is released"
    );
    // Start only after checking the untouched receiver under the lock.
    let traffic = teardown.event_proxy(&events, event_receiver, &sender, |event| {
        matches!(event, PluginInstruction::Update(_))
    });
    transaction.commit().unwrap();
    observed!(
        teardown,
        completion.map_err(|e| format!(
            "database contention stalled data requests or input barriers: {e}"
        ))
    );

    // The poller can win the race with the writer's explicit refresh.
    observed!(
        teardown,
        traffic.wait("clipboard refresh and delivery", |events| {
            (events
                .iter()
                .any(|e| matches!(e, PluginInstruction::RefreshDataWatches { .. }))
                && events
                    .iter()
                    .any(|e| matches!(e, PluginInstruction::Update(_))))
            .then_some(())
        })
    );
    teardown.finish();
    let mut delivered = false;
    for event in traffic.lock().iter() {
        match event {
            PluginInstruction::RefreshDataWatches {
                namespace,
                entities,
            } => {
                assert_eq!(namespace, project_data::store::SHARED);
                assert!(entities.contains("clipboard_history"));
            },
            PluginInstruction::Update(updates) => {
                assert!(
                    !delivered,
                    "a commit must not deliver duplicate watch changes"
                );
                assert_eq!(updates.len(), 1);
                assert_eq!(updates[0].0, Some(crate::PluginId::new(1)));
                assert_eq!(updates[0].1, Some(ClientId::new(1)));
                assert!(
                    matches!(&updates[0].2, Event::PluginDataChanged { watch_id, rows, .. }
                    if *watch_id == watch.watch_id && rows.rows.len() == 1
                    && rows.get(&rows.rows[0], "content") == Some(&DataValue::Blob(b"contended copy".to_vec())))
                );
                delivered = true;
            },
            event => panic!("expected clipboard watch refresh or delivery: {event:?}"),
        }
    }
    assert!(delivered);
}
