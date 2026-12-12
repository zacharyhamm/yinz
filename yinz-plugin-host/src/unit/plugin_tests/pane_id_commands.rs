use super::*;
use yinz_types::internal_ids::TabId;

#[test]
#[serial(plugin_tests)]
pub fn hide_pane_with_id_plugin_command() {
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
        Event::Key(KeyWithModifier::new(BareKey::Char('a')).with_alt_modifier()), // this triggers the enent in the fixture plugin
    )]));
    observed!(
        teardown,
        received_screen_instructions.seen_since(checkpoint, "SuppressPane", 1, |e| matches!(
            e,
            ScreenInstruction::SuppressPane(..)
        ))
    );
    teardown.finish();
    let suppress_pane_event = received_screen_instructions
        .lock()
        .iter()
        .find_map(|i| {
            if let ScreenInstruction::SuppressPane(..) = i {
                Some(i.clone())
            } else {
                None
            }
        })
        .clone();
    assert_snapshot!(format!("{:#?}", suppress_pane_event));
}

#[test]
#[serial(plugin_tests)]
pub fn show_pane_with_id_plugin_command() {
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
        Event::Key(KeyWithModifier::new(BareKey::Char('b')).with_alt_modifier()), // this triggers the enent in the fixture plugin
    )]));
    observed!(
        teardown,
        received_screen_instructions.seen_since(checkpoint, "FocusPaneWithId", 1, |e| matches!(
            e,
            ScreenInstruction::FocusPaneWithId(..)
        ))
    );
    teardown.finish();
    let focus_pane_event = received_screen_instructions
        .lock()
        .iter()
        .find_map(|i| {
            if let ScreenInstruction::FocusPaneWithId(..) = i {
                Some(i.clone())
            } else {
                None
            }
        })
        .clone();
    assert_snapshot!(format!("{:#?}", focus_pane_event));
}

#[test]
#[serial(plugin_tests)]
pub fn open_command_pane_background_plugin_command() {
    let temp_folder = tempdir().unwrap(); // placed explicitly in the test scope because its
                                          // destructor removes the directory
    let plugin_host_folder = PathBuf::from(temp_folder.path());
    let cache_path = plugin_host_folder.join("permissions_test.kdl");
    let (plugin_thread_sender, pty_receiver, screen_receiver, mut teardown) =
        owned_pty(Some(plugin_host_folder), None, None);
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
    let received_pty_instructions = teardown.pty_log(pty_receiver);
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
    teardown.watch_launch(Cmd::OpenCommandPaneBackground);
    let checkpoint = received_pty_instructions.lock().len();
    let _ = plugin_thread_sender.send(PluginInstruction::Update(vec![(
        None,
        Some(client_id),
        Event::Key(KeyWithModifier::new(BareKey::Char('c')).with_alt_modifier()), // this triggers the enent in the fixture plugin
    )]));
    observed!(
        teardown,
        received_pty_instructions.seen_since(checkpoint, "SpawnTerminal", 1, |e| matches!(
            e,
            PtyInstruction::SpawnTerminal(..)
        ))
    );
    observed!(
        teardown,
        teardown.key_reply(Cmd::OpenCommandPaneBackground, client_id)
    );
    teardown.finish();
    let new_tab_event = received_pty_instructions.lock().iter().find_map(|i| {
        if let PtyInstruction::SpawnTerminal(..) = i {
            i.snapshot_copy()
        } else {
            None
        }
    });
    // we do the replace below to avoid the randomness of the temporary folder in the snapshot
    // while still testing it
    assert_snapshot!(
        format!("{:#?}", new_tab_event).replace(&format!("{:?}", temp_folder.path()), "\"CWD\"")
    );
}

#[test]
#[serial(plugin_tests)]
pub fn rerun_command_pane_plugin_command() {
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
        Event::Key(KeyWithModifier::new(BareKey::Char('d')).with_alt_modifier()), // this triggers the enent in the fixture plugin
    )]));
    observed!(
        teardown,
        received_screen_instructions.seen_since(checkpoint, "RerunCommandPane", 1, |e| matches!(
            e,
            ScreenInstruction::RerunCommandPane(..)
        ))
    );
    teardown.finish();
    let rerun_command_pane_event = received_screen_instructions
        .lock()
        .iter()
        .find_map(|i| {
            if let ScreenInstruction::RerunCommandPane(..) = i {
                Some(i.clone())
            } else {
                None
            }
        })
        .clone();
    assert_snapshot!(format!("{:#?}", rerun_command_pane_event));
}

#[test]
#[serial(plugin_tests)]
pub fn resize_pane_with_id_plugin_command() {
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
        Event::Key(KeyWithModifier::new(BareKey::Char('e')).with_alt_modifier()), // this triggers the enent in the fixture plugin
    )]));
    observed!(
        teardown,
        received_screen_instructions.seen_since(checkpoint, "ResizePane", 1, |e| matches!(
            e,
            ScreenInstruction::ResizePane { .. }
        ))
    );
    teardown.finish();
    let rerun_command_pane_event = received_screen_instructions
        .lock()
        .iter()
        .find_map(|i| {
            if let ScreenInstruction::ResizePane {
                target: PaneTarget::PaneUnreported(_),
                ..
            } = i
            {
                Some(i.clone())
            } else {
                None
            }
        })
        .clone();
    assert_snapshot!(format!("{:#?}", rerun_command_pane_event));
}

#[test]
#[serial(plugin_tests)]
pub fn edit_scrollback_for_pane_with_id_plugin_command() {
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
        Event::Key(KeyWithModifier::new(BareKey::Char('f')).with_alt_modifier()), // this triggers the enent in the fixture plugin
    )]));
    observed!(
        teardown,
        received_screen_instructions.seen_since(checkpoint, "EditScrollback", 1, |e| matches!(
            e,
            ScreenInstruction::EditScrollback { .. }
        ))
    );
    teardown.finish();
    let rerun_command_pane_event = received_screen_instructions
        .lock()
        .iter()
        .find_map(|i| {
            if let ScreenInstruction::EditScrollback {
                target: PaneTarget::PaneUnreported(_),
                ansi: false,
                ..
            } = i
            {
                Some(i.clone())
            } else {
                None
            }
        })
        .clone();
    assert_snapshot!(format!("{:#?}", rerun_command_pane_event));
}

#[test]
#[serial(plugin_tests)]
pub fn write_to_pane_id_plugin_command() {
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
        Event::Key(KeyWithModifier::new(BareKey::Char('g')).with_alt_modifier()), // this triggers the enent in the fixture plugin
    )]));
    observed!(
        teardown,
        received_screen_instructions.seen_since(checkpoint, "WriteToPaneId", 1, |e| matches!(
            e,
            ScreenInstruction::WriteToPaneId(..)
        ))
    );
    teardown.finish();
    let rerun_command_pane_event = received_screen_instructions
        .lock()
        .iter()
        .find_map(|i| {
            if let ScreenInstruction::WriteToPaneId(..) = i {
                Some(i.clone())
            } else {
                None
            }
        })
        .clone();
    assert_snapshot!(format!("{:#?}", rerun_command_pane_event));
}

#[test]
#[serial(plugin_tests)]
pub fn write_chars_to_pane_id_plugin_command() {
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
        Event::Key(KeyWithModifier::new(BareKey::Char('h')).with_alt_modifier()), // this triggers the enent in the fixture plugin
    )]));
    observed!(
        teardown,
        received_screen_instructions.seen_since(checkpoint, "WriteToPaneId", 1, |e| matches!(
            e,
            ScreenInstruction::WriteToPaneId(..)
        ))
    );
    teardown.finish();
    let rerun_command_pane_event = received_screen_instructions
        .lock()
        .iter()
        .find_map(|i| {
            if let ScreenInstruction::WriteToPaneId(..) = i {
                Some(i.clone())
            } else {
                None
            }
        })
        .clone();
    assert_snapshot!(format!("{:#?}", rerun_command_pane_event));
}

#[test]
#[serial(plugin_tests)]
pub fn move_pane_with_pane_id_plugin_command() {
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
        Event::Key(KeyWithModifier::new(BareKey::Char('i')).with_alt_modifier()), // this triggers the enent in the fixture plugin
    )]));
    observed!(
        teardown,
        received_screen_instructions.seen_since(checkpoint, "MovePane", 1, |e| matches!(
            e,
            ScreenInstruction::MovePane { .. }
        ))
    );
    teardown.finish();
    let screen_instruction = received_screen_instructions
        .lock()
        .iter()
        .find_map(|i| {
            if let ScreenInstruction::MovePane {
                target: PaneTarget::PaneUnreported(_),
                movement: PaneMovement::Next,
                ..
            } = i
            {
                Some(i.clone())
            } else {
                None
            }
        })
        .clone();
    assert_snapshot!(format!("{:#?}", screen_instruction));
}

#[test]
#[serial(plugin_tests)]
pub fn move_pane_with_pane_id_in_direction_plugin_command() {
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
        Event::Key(KeyWithModifier::new(BareKey::Char('j')).with_alt_modifier()), // this triggers the enent in the fixture plugin
    )]));
    observed!(
        teardown,
        received_screen_instructions.seen_since(checkpoint, "MovePane", 1, |e| matches!(
            e,
            ScreenInstruction::MovePane { .. }
        ))
    );
    teardown.finish();
    let screen_instruction = received_screen_instructions
        .lock()
        .iter()
        .find_map(|i| {
            if let ScreenInstruction::MovePane {
                target: PaneTarget::PaneUnreported(_),
                ..
            } = i
            {
                Some(i.clone())
            } else {
                None
            }
        })
        .clone();
    assert_snapshot!(format!("{:#?}", screen_instruction));
}

#[test]
#[serial(plugin_tests)]
pub fn clear_screen_for_pane_id_plugin_command() {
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
        Event::Key(KeyWithModifier::new(BareKey::Char('k')).with_alt_modifier()), // this triggers the enent in the fixture plugin
    )]));
    observed!(
        teardown,
        received_screen_instructions.seen_since(checkpoint, "ClearScreen", 1, |e| matches!(
            e,
            ScreenInstruction::ClearScreen { .. }
        ))
    );
    teardown.finish();
    let screen_instruction = received_screen_instructions
        .lock()
        .iter()
        .find_map(|i| {
            if let ScreenInstruction::ClearScreen {
                target: PaneTarget::PaneUnreported(_),
                ..
            } = i
            {
                Some(i.clone())
            } else {
                None
            }
        })
        .clone();
    assert_snapshot!(format!("{:#?}", screen_instruction));
}

#[test]
#[serial(plugin_tests)]
pub fn scroll_up_in_pane_id_plugin_command() {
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
        Event::Key(KeyWithModifier::new(BareKey::Char('l')).with_alt_modifier()), // this triggers the enent in the fixture plugin
    )]));
    observed!(
        teardown,
        received_screen_instructions.seen_since(checkpoint, "Scroll", 1, |e| matches!(
            e,
            ScreenInstruction::Scroll { .. }
        ))
    );
    teardown.finish();
    let screen_instruction = received_screen_instructions
        .lock()
        .iter()
        .find_map(|i| {
            if let ScreenInstruction::Scroll {
                target: PaneTarget::PaneUnreported(_),
                motion: ScrollMotion::Up,
                ..
            } = i
            {
                Some(i.clone())
            } else {
                None
            }
        })
        .clone();
    assert_snapshot!(format!("{:#?}", screen_instruction));
}

#[test]
#[serial(plugin_tests)]
pub fn scroll_down_in_pane_id_plugin_command() {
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
        Event::Key(KeyWithModifier::new(BareKey::Char('m')).with_alt_modifier()), // this triggers the enent in the fixture plugin
    )]));
    observed!(
        teardown,
        received_screen_instructions.seen_since(checkpoint, "Scroll", 1, |e| matches!(
            e,
            ScreenInstruction::Scroll { .. }
        ))
    );
    teardown.finish();
    let screen_instruction = received_screen_instructions
        .lock()
        .iter()
        .find_map(|i| {
            if let ScreenInstruction::Scroll {
                target: PaneTarget::PaneUnreported(_),
                motion: ScrollMotion::Down,
                ..
            } = i
            {
                Some(i.clone())
            } else {
                None
            }
        })
        .clone();
    assert_snapshot!(format!("{:#?}", screen_instruction));
}

#[test]
#[serial(plugin_tests)]
pub fn scroll_to_top_in_pane_id_plugin_command() {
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
        Event::Key(KeyWithModifier::new(BareKey::Char('n')).with_alt_modifier()), // this triggers the enent in the fixture plugin
    )]));
    observed!(
        teardown,
        received_screen_instructions.seen_since(checkpoint, "Scroll", 1, |e| matches!(
            e,
            ScreenInstruction::Scroll { .. }
        ))
    );
    teardown.finish();
    let screen_instruction = received_screen_instructions
        .lock()
        .iter()
        .find_map(|i| {
            if let ScreenInstruction::Scroll {
                target: PaneTarget::PaneUnreported(_),
                motion: ScrollMotion::ToTop,
                ..
            } = i
            {
                Some(i.clone())
            } else {
                None
            }
        })
        .clone();
    assert_snapshot!(format!("{:#?}", screen_instruction));
}

#[test]
#[serial(plugin_tests)]
pub fn scroll_to_bottom_in_pane_id_plugin_command() {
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
        Event::Key(KeyWithModifier::new(BareKey::Char('o')).with_alt_modifier()), // this triggers the enent in the fixture plugin
    )]));
    observed!(
        teardown,
        received_screen_instructions.seen_since(checkpoint, "Scroll", 1, |e| matches!(
            e,
            ScreenInstruction::Scroll { .. }
        ))
    );
    teardown.finish();
    let screen_instruction = received_screen_instructions
        .lock()
        .iter()
        .find_map(|i| {
            if let ScreenInstruction::Scroll {
                target: PaneTarget::PaneUnreported(_),
                motion: ScrollMotion::ToBottom,
                ..
            } = i
            {
                Some(i.clone())
            } else {
                None
            }
        })
        .clone();
    assert_snapshot!(format!("{:#?}", screen_instruction));
}

#[test]
#[serial(plugin_tests)]
pub fn page_scroll_up_in_pane_id_plugin_command() {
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
        Event::Key(KeyWithModifier::new(BareKey::Char('p')).with_alt_modifier()), // this triggers the enent in the fixture plugin
    )]));
    observed!(
        teardown,
        received_screen_instructions.seen_since(checkpoint, "Scroll", 1, |e| matches!(
            e,
            ScreenInstruction::Scroll { .. }
        ))
    );
    teardown.finish();
    let screen_instruction = received_screen_instructions
        .lock()
        .iter()
        .find_map(|i| {
            if let ScreenInstruction::Scroll {
                target: PaneTarget::PaneUnreported(_),
                motion: ScrollMotion::PageUp,
                ..
            } = i
            {
                Some(i.clone())
            } else {
                None
            }
        })
        .clone();
    assert_snapshot!(format!("{:#?}", screen_instruction));
}

#[test]
#[serial(plugin_tests)]
pub fn page_scroll_down_in_pane_id_plugin_command() {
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
        Event::Key(KeyWithModifier::new(BareKey::Char('q')).with_alt_modifier()), // this triggers the enent in the fixture plugin
    )]));
    observed!(
        teardown,
        received_screen_instructions.seen_since(checkpoint, "Scroll", 1, |e| matches!(
            e,
            ScreenInstruction::Scroll { .. }
        ))
    );
    teardown.finish();
    let screen_instruction = received_screen_instructions
        .lock()
        .iter()
        .find_map(|i| {
            if let ScreenInstruction::Scroll {
                target: PaneTarget::PaneUnreported(_),
                motion: ScrollMotion::PageDown,
                ..
            } = i
            {
                Some(i.clone())
            } else {
                None
            }
        })
        .clone();
    assert_snapshot!(format!("{:#?}", screen_instruction));
}

#[test]
#[serial(plugin_tests)]
pub fn toggle_pane_id_fullscreen_plugin_command() {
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
        Event::Key(KeyWithModifier::new(BareKey::Char('r')).with_alt_modifier()), // this triggers the enent in the fixture plugin
    )]));
    observed!(
        teardown,
        received_screen_instructions.seen_since(checkpoint, "ToggleFullscreen", 1, |e| matches!(
            e,
            ScreenInstruction::ToggleFullscreen { .. }
        ))
    );
    teardown.finish();
    let screen_instruction = received_screen_instructions
        .lock()
        .iter()
        .find_map(|i| {
            if let ScreenInstruction::ToggleFullscreen {
                target: PaneTarget::PaneUnreported(_),
                no_ui: false,
                ..
            } = i
            {
                Some(i.clone())
            } else {
                None
            }
        })
        .clone();
    assert_snapshot!(format!("{:#?}", screen_instruction));
}

#[test]
#[serial(plugin_tests)]
pub fn toggle_pane_embed_or_eject_for_pane_id_plugin_command() {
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
        Event::Key(KeyWithModifier::new(BareKey::Char('s')).with_alt_modifier()), // this triggers the enent in the fixture plugin
    )]));
    observed!(
        teardown,
        received_screen_instructions.seen_since(
            checkpoint,
            "TogglePaneEmbedOrFloating",
            1,
            |e| matches!(e, ScreenInstruction::TogglePaneEmbedOrFloating { .. })
        )
    );
    teardown.finish();
    let screen_instruction = received_screen_instructions
        .lock()
        .iter()
        .find_map(|i| {
            if let ScreenInstruction::TogglePaneEmbedOrFloating {
                target: PaneTarget::PaneUnreported(_),
                ..
            } = i
            {
                Some(i.clone())
            } else {
                None
            }
        })
        .clone();
    assert_snapshot!(format!("{:#?}", screen_instruction));
}
