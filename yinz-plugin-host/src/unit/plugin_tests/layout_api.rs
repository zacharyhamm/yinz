use super::*;
use yinz_types::internal_ids::TabId;

#[test]
#[serial(plugin_tests)]
pub fn generate_random_name_plugin_command() {
    let temp_folder = tempdir().unwrap();
    let fixture = external_fixture(temp_folder.path(), &[PermissionType::ReadApplicationState]);
    let plugin_host_folder = PathBuf::from(temp_folder.path());
    let (plugin_thread_sender, screen_receiver, teardown) =
        owned_default(Some(plugin_host_folder.clone()), None);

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
    let client_id = ClientId::new(1);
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

    let checkpoint = received_screen_instructions.lock().len();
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

    let plugin_bytes_event = Some(observed!(
        teardown,
        received_screen_instructions.described(
            "plugin_bytes_event",
            |instructions| {
                instructions.iter().skip(checkpoint).find_map(|i| {
                    if let ScreenInstruction::PluginBytes(plugin_render_assets) = i {
                        for plugin_render_asset in plugin_render_assets {
                            let plugin_bytes = plugin_render_asset.bytes.clone();
                            let plugin_bytes =
                                String::from_utf8_lossy(plugin_bytes.as_slice()).to_string();
                            if plugin_bytes.contains("Generated name") {
                                return Some(plugin_bytes);
                            }
                        }
                    }
                    None
                })
            },
            describe_renders,
        )
    ));
    teardown.finish();
    assert_snapshot!(format!("{:#?}", plugin_bytes_event));
}

#[test]
#[serial(plugin_tests)]
pub fn dump_layout_success_plugin_command() {
    let temp_folder = tempdir().unwrap();
    let fixture = external_fixture(temp_folder.path(), &[PermissionType::ReadApplicationState]);
    let plugin_host_folder = PathBuf::from(temp_folder.path());
    let (plugin_thread_sender, screen_receiver, teardown) =
        owned_default(Some(plugin_host_folder.clone()), None);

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
    let client_id = ClientId::new(1);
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

    let checkpoint = received_screen_instructions.lock().len();
    // Send Ctrl+Shift+B to trigger dump_layout("default")
    let _ = plugin_thread_sender.send(PluginInstruction::Update(vec![(
        None,
        Some(client_id),
        Event::Key(
            KeyWithModifier::new(BareKey::Char('b'))
                .with_ctrl_modifier()
                .with_shift_modifier(),
        ),
    )]));

    let plugin_bytes_event = Some(observed!(
        teardown,
        received_screen_instructions.described(
            "plugin_bytes_event",
            |instructions| {
                instructions.iter().skip(checkpoint).find_map(|i| {
                    if let ScreenInstruction::PluginBytes(plugin_render_assets) = i {
                        for plugin_render_asset in plugin_render_assets {
                            let plugin_bytes = plugin_render_asset.bytes.clone();
                            let plugin_bytes =
                                String::from_utf8_lossy(plugin_bytes.as_slice()).to_string();
                            if plugin_bytes.contains("Layout dump") {
                                return Some(plugin_bytes);
                            }
                        }
                    }
                    None
                })
            },
            describe_renders,
        )
    ));
    teardown.finish();
    assert_snapshot!(format!("{:#?}", plugin_bytes_event));
}

/// Exercise the guest data API through host dispatch by declaring an entity, writing rows,
/// searching, counting and watching them.
#[test]
#[serial(plugin_tests)]
pub fn data_store_plugin_commands() {
    let temp_folder = tempdir().unwrap();
    let fixture = external_fixture(temp_folder.path(), &[PermissionType::PluginData]);
    let plugin_host_folder = PathBuf::from(temp_folder.path());
    let (plugin_thread_sender, screen_receiver, teardown) =
        owned_default(Some(plugin_host_folder.clone()), None);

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
    let client_id = ClientId::new(1);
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

    // Ctrl+Shift+K runs the whole data store round trip in the fixture plugin
    let _ = plugin_thread_sender.send(PluginInstruction::Update(vec![(
        None,
        Some(client_id),
        Event::Key(
            KeyWithModifier::new(BareKey::Char('k'))
                .with_ctrl_modifier()
                .with_shift_modifier(),
        ),
    )]));

    let plugin_bytes_event = Some(observed!(
        teardown,
        received_screen_instructions.described(
            "plugin_bytes_event",
            |instructions| {
                instructions.iter().find_map(|i| {
                    if let ScreenInstruction::PluginBytes(plugin_render_assets) = i {
                        for plugin_render_asset in plugin_render_assets {
                            let plugin_bytes = plugin_render_asset.bytes.clone();
                            let plugin_bytes =
                                String::from_utf8_lossy(plugin_bytes.as_slice()).to_string();
                            if plugin_bytes.contains("Data store") {
                                return Some(plugin_bytes);
                            }
                        }
                    }
                    None
                })
            },
            describe_renders,
        )
    ));
    teardown.finish();
    assert_snapshot!(format!("{:#?}", plugin_bytes_event));
}

#[test]
#[serial(plugin_tests)]
pub fn dump_layout_not_found_plugin_command() {
    let temp_folder = tempdir().unwrap();
    let fixture = external_fixture(temp_folder.path(), &[PermissionType::ReadApplicationState]);
    let plugin_host_folder = PathBuf::from(temp_folder.path());
    let (plugin_thread_sender, screen_receiver, teardown) =
        owned_default(Some(plugin_host_folder.clone()), None);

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
    let client_id = ClientId::new(1);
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

    let checkpoint = received_screen_instructions.lock().len();
    // Send Ctrl+Shift+C to trigger dump_layout("nonexistent_layout_xyz")
    let _ = plugin_thread_sender.send(PluginInstruction::Update(vec![(
        None,
        Some(client_id),
        Event::Key(
            KeyWithModifier::new(BareKey::Char('c'))
                .with_ctrl_modifier()
                .with_shift_modifier(),
        ),
    )]));

    let plugin_bytes_event = Some(observed!(
        teardown,
        received_screen_instructions.described(
            "plugin_bytes_event",
            |instructions| {
                instructions.iter().skip(checkpoint).find_map(|i| {
                    if let ScreenInstruction::PluginBytes(plugin_render_assets) = i {
                        for plugin_render_asset in plugin_render_assets {
                            let plugin_bytes = plugin_render_asset.bytes.clone();
                            let plugin_bytes =
                                String::from_utf8_lossy(plugin_bytes.as_slice()).to_string();
                            if plugin_bytes.contains("Layout dump error") {
                                return Some(plugin_bytes);
                            }
                        }
                    }
                    None
                })
            },
            describe_renders,
        )
    ));
    teardown.finish();
    assert_snapshot!(format!("{:#?}", plugin_bytes_event));
}

#[test]
#[serial(plugin_tests)]
pub fn get_layout_dir_plugin_command() {
    let temp_folder = tempdir().unwrap();
    let fixture = external_fixture(temp_folder.path(), &[PermissionType::ReadApplicationState]);
    let plugin_host_folder = PathBuf::from(temp_folder.path());
    let (plugin_thread_sender, screen_receiver, teardown) =
        owned_default(Some(plugin_host_folder.clone()), None);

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
    let client_id = ClientId::new(1);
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

    let checkpoint = received_screen_instructions.lock().len();
    // Send Ctrl+Shift+D to trigger get_layout_dir()
    let _ = plugin_thread_sender.send(PluginInstruction::Update(vec![(
        None,
        Some(client_id),
        Event::Key(
            KeyWithModifier::new(BareKey::Char('d'))
                .with_ctrl_modifier()
                .with_shift_modifier(),
        ),
    )]));

    let plugin_bytes_event = Some(observed!(
        teardown,
        received_screen_instructions.described(
            "plugin_bytes_event",
            |instructions| {
                instructions.iter().skip(checkpoint).find_map(|i| {
                    if let ScreenInstruction::PluginBytes(plugin_render_assets) = i {
                        for plugin_render_asset in plugin_render_assets {
                            let plugin_bytes = plugin_render_asset.bytes.clone();
                            let plugin_bytes =
                                String::from_utf8_lossy(plugin_bytes.as_slice()).to_string();
                            if plugin_bytes.contains("Got layout folder") {
                                return Some(plugin_bytes);
                            }
                        }
                    }
                    None
                })
            },
            describe_renders,
        )
    ));
    teardown.finish();
    assert_snapshot!(format!("{:#?}", plugin_bytes_event));
}

fn answer_layout_query(instruction: &ScreenInstruction) {
    match instruction {
        ScreenInstruction::GetFocusedPaneInfo {
            response_channel, ..
        } => response_channel
            .send(yinz_types::data::GetFocusedPaneInfoResponse::Ok {
                tab_id: TabId::new(1),
                pane_id: PaneId::Plugin(crate::PluginId::new(0)),
            })
            .expect("focused pane query is still waiting"),
        ScreenInstruction::DumpLayoutToPlugin {
            response_channel, ..
        } => response_channel
            .send(crate::DumpSessionLayoutResponse {
                layout_result: Ok("layout { pane; }".into()),
                metadata: None,
            })
            .expect("session layout query is still waiting"),
        _ => {},
    }
}

#[test]
#[serial(plugin_tests)]
pub fn get_focused_pane_info_plugin_command() {
    let temp_folder = tempdir().unwrap();
    let fixture = external_fixture(temp_folder.path(), &[PermissionType::ReadApplicationState]);
    let plugin_host_folder = PathBuf::from(temp_folder.path());
    let (plugin_thread_sender, screen_receiver, mut teardown) =
        owned_default(Some(plugin_host_folder.clone()), None);

    let received_screen_instructions = teardown.screen_with(screen_receiver, answer_layout_query);

    let plugin_should_float = Some(false);
    let plugin_title = Some("test_plugin".to_owned());
    let run_plugin = RunPluginOrAlias::RunPlugin(RunPlugin {
        _allow_exec_host_cmd: false,
        location: RunPluginLocation::File(fixture),
        configuration: Default::default(),
        ..Default::default()
    });
    let tab_index = 1;
    let client_id = ClientId::new(1);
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

    let checkpoint = received_screen_instructions.lock().len();
    teardown.witness().watch(&[Cmd::GetFocusedPaneInfo]);
    // Send Ctrl+Shift+E to trigger get_focused_pane_info()
    let _ = plugin_thread_sender.send(PluginInstruction::Update(vec![(
        None,
        Some(client_id),
        Event::Key(
            KeyWithModifier::new(BareKey::Char('e'))
                .with_ctrl_modifier()
                .with_shift_modifier(),
        ),
    )]));

    let focused_pane_info_query = Some(observed!(
        teardown,
        received_screen_instructions.described(
            "focused_pane_info_query",
            |instructions| {
                instructions.iter().skip(checkpoint).find_map(|i| {
                    if let ScreenInstruction::GetFocusedPaneInfo { .. } = i {
                        Some(i.clone())
                    } else {
                        None
                    }
                })
            },
            describe_renders,
        )
    ));
    observed!(
        teardown,
        teardown.key_reply(Cmd::GetFocusedPaneInfo, client_id)
    );
    teardown.finish();
    assert_snapshot!(format!("{:#?}", focused_pane_info_query));
}

#[test]
#[serial(plugin_tests)]
pub fn dump_session_layout_plugin_command() {
    let temp_folder = tempdir().unwrap();
    let fixture = external_fixture(temp_folder.path(), &[PermissionType::ReadApplicationState]);
    let plugin_host_folder = PathBuf::from(temp_folder.path());
    let (plugin_thread_sender, screen_receiver, mut teardown) =
        owned_default(Some(plugin_host_folder.clone()), None);

    let received_screen_instructions = teardown.screen_with(screen_receiver, answer_layout_query);

    let plugin_should_float = Some(false);
    let plugin_title = Some("test_plugin".to_owned());
    let run_plugin = RunPluginOrAlias::RunPlugin(RunPlugin {
        _allow_exec_host_cmd: false,
        location: RunPluginLocation::File(fixture),
        configuration: Default::default(),
        ..Default::default()
    });
    let tab_index = 1;
    let client_id = ClientId::new(1);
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

    let checkpoint = received_screen_instructions.lock().len();
    teardown.witness().watch(&[Cmd::DumpSessionLayout]);
    // Send Ctrl+Shift+F to trigger dump_session_layout()
    let _ = plugin_thread_sender.send(PluginInstruction::Update(vec![(
        None,
        Some(client_id),
        Event::Key(
            KeyWithModifier::new(BareKey::Char('f'))
                .with_ctrl_modifier()
                .with_shift_modifier(),
        ),
    )]));

    let dump_layout_instruction = Some(observed!(
        teardown,
        received_screen_instructions.described(
            "dump_layout_instruction",
            |instructions| {
                instructions.iter().skip(checkpoint).find_map(|i| {
                    if let ScreenInstruction::DumpLayoutToPlugin {
                        plugin_id,
                        tab_index,
                        ..
                    } = i
                    {
                        // The trace records variable timing; snapshot the requested plugin and tab.
                        return Some((*plugin_id, *tab_index));
                    }
                    None
                })
            },
            describe_renders,
        )
    ));
    observed!(
        teardown,
        teardown.key_reply(Cmd::DumpSessionLayout, client_id)
    );
    teardown.finish();
    assert_snapshot!(format!("{:#?}", dump_layout_instruction));
}

#[test]
#[serial(plugin_tests)]
pub fn dump_session_layout_for_tab_plugin_command() {
    let temp_folder = tempdir().unwrap();
    let fixture = external_fixture(temp_folder.path(), &[PermissionType::ReadApplicationState]);
    let plugin_host_folder = PathBuf::from(temp_folder.path());
    let (plugin_thread_sender, screen_receiver, mut teardown) =
        owned_default(Some(plugin_host_folder.clone()), None);

    let received_screen_instructions = teardown.screen_with(screen_receiver, answer_layout_query);

    let plugin_should_float = Some(false);
    let plugin_title = Some("test_plugin".to_owned());
    let run_plugin = RunPluginOrAlias::RunPlugin(RunPlugin {
        _allow_exec_host_cmd: false,
        location: RunPluginLocation::File(fixture),
        configuration: Default::default(),
        ..Default::default()
    });
    let tab_index = 1;
    let client_id = ClientId::new(1);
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

    let checkpoint = received_screen_instructions.lock().len();
    teardown.witness().watch(&[Cmd::DumpSessionLayout]);
    // Send Ctrl+Shift+G to trigger dump_session_layout_for_tab(0)
    let _ = plugin_thread_sender.send(PluginInstruction::Update(vec![(
        None,
        Some(client_id),
        Event::Key(
            KeyWithModifier::new(BareKey::Char('g'))
                .with_ctrl_modifier()
                .with_shift_modifier(),
        ),
    )]));

    let dump_layout_instruction = Some(observed!(
        teardown,
        received_screen_instructions.described(
            "dump_layout_instruction",
            |instructions| {
                instructions.iter().skip(checkpoint).find_map(|i| {
                    if let ScreenInstruction::DumpLayoutToPlugin {
                        plugin_id,
                        tab_index,
                        ..
                    } = i
                    {
                        // The trace records variable timing; snapshot the requested plugin and tab.
                        return Some((*plugin_id, *tab_index));
                    }
                    None
                })
            },
            describe_renders,
        )
    ));
    observed!(
        teardown,
        teardown.key_reply(Cmd::DumpSessionLayout, client_id)
    );
    teardown.finish();
    assert_snapshot!(format!("{:#?}", dump_layout_instruction));
}

#[test]
#[serial(plugin_tests)]
pub fn parse_layout_success_plugin_command() {
    let temp_folder = tempdir().unwrap();
    let fixture = external_fixture(temp_folder.path(), &[PermissionType::ReadApplicationState]);
    let plugin_host_folder = PathBuf::from(temp_folder.path());
    let (plugin_thread_sender, screen_receiver, teardown) =
        owned_default(Some(plugin_host_folder.clone()), None);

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
    let client_id = ClientId::new(1);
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

    let checkpoint = received_screen_instructions.lock().len();
    // Send Ctrl+Shift+H to trigger parse_layout() with valid KDL
    let _ = plugin_thread_sender.send(PluginInstruction::Update(vec![(
        None,
        Some(client_id),
        Event::Key(
            KeyWithModifier::new(BareKey::Char('h'))
                .with_ctrl_modifier()
                .with_shift_modifier(),
        ),
    )]));

    let plugin_bytes_event = Some(observed!(
        teardown,
        received_screen_instructions.described(
            "plugin_bytes_event",
            |instructions| {
                instructions.iter().skip(checkpoint).find_map(|i| {
                    if let ScreenInstruction::PluginBytes(plugin_render_assets) = i {
                        for plugin_render_asset in plugin_render_assets {
                            let plugin_bytes = plugin_render_asset.bytes.clone();
                            let plugin_bytes =
                                String::from_utf8_lossy(plugin_bytes.as_slice()).to_string();
                            if plugin_bytes.contains("Parse success") {
                                return Some(plugin_bytes);
                            }
                        }
                    }
                    None
                })
            },
            describe_renders,
        )
    ));
    teardown.finish();
    assert_snapshot!(format!("{:#?}", plugin_bytes_event));
}

#[test]
#[serial(plugin_tests)]
pub fn parse_layout_error_plugin_command() {
    let temp_folder = tempdir().unwrap();
    let fixture = external_fixture(temp_folder.path(), &[PermissionType::ReadApplicationState]);
    let plugin_host_folder = PathBuf::from(temp_folder.path());
    let (plugin_thread_sender, screen_receiver, teardown) =
        owned_default(Some(plugin_host_folder.clone()), None);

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
    let client_id = ClientId::new(1);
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

    let checkpoint = received_screen_instructions.lock().len();
    // Send Ctrl+Shift+I to trigger parse_layout() with invalid KDL
    let _ = plugin_thread_sender.send(PluginInstruction::Update(vec![(
        None,
        Some(client_id),
        Event::Key(
            KeyWithModifier::new(BareKey::Char('i'))
                .with_ctrl_modifier()
                .with_shift_modifier(),
        ),
    )]));

    let plugin_bytes_event = Some(observed!(
        teardown,
        received_screen_instructions.described(
            "plugin_bytes_event",
            |instructions| {
                instructions.iter().skip(checkpoint).find_map(|i| {
                    if let ScreenInstruction::PluginBytes(plugin_render_assets) = i {
                        for plugin_render_asset in plugin_render_assets {
                            let plugin_bytes = plugin_render_asset.bytes.clone();
                            let plugin_bytes =
                                String::from_utf8_lossy(plugin_bytes.as_slice()).to_string();
                            if plugin_bytes.contains("Parse error:") {
                                return Some(plugin_bytes);
                            }
                        }
                    }
                    None
                })
            },
            describe_renders,
        )
    ));
    teardown.finish();
    assert_snapshot!(format!("{:#?}", plugin_bytes_event));
}

#[test]
#[serial(plugin_tests)]
pub fn save_layout_success_plugin_command() {
    let temp_folder = tempdir().unwrap();
    let fixture = external_fixture(
        temp_folder.path(),
        &[
            PermissionType::ChangeApplicationState,
            PermissionType::OpenFiles,
            PermissionType::OpenTerminalsOrPlugins,
            PermissionType::RunCommands,
        ],
    );
    let plugin_host_folder = PathBuf::from(temp_folder.path());
    let (plugin_thread_sender, screen_receiver, teardown) =
        owned_default(Some(plugin_host_folder.clone()), None);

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
    let client_id = ClientId::new(1);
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

    let checkpoint = received_screen_instructions.lock().len();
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

    let plugin_bytes_event = Some(observed!(
        teardown,
        received_screen_instructions.described(
            "plugin_bytes_event",
            |instructions| {
                instructions.iter().skip(checkpoint).find_map(|i| {
                    if let ScreenInstruction::PluginBytes(plugin_render_assets) = i {
                        for plugin_render_asset in plugin_render_assets {
                            let plugin_bytes = plugin_render_asset.bytes.clone();
                            let plugin_bytes =
                                String::from_utf8_lossy(plugin_bytes.as_slice()).to_string();
                            if plugin_bytes.contains("Save layout") {
                                return Some(plugin_bytes);
                            }
                        }
                    }
                    None
                })
            },
            describe_renders,
        )
    ));
    teardown.finish();
    assert_snapshot!(format!("{:#?}", plugin_bytes_event));
}

#[test]
#[serial(plugin_tests)]
pub fn save_layout_already_exists_plugin_command() {
    let temp_folder = tempdir().unwrap();
    let fixture = external_fixture(
        temp_folder.path(),
        &[
            PermissionType::ChangeApplicationState,
            PermissionType::OpenFiles,
            PermissionType::OpenTerminalsOrPlugins,
            PermissionType::RunCommands,
        ],
    );
    let plugin_host_folder = PathBuf::from(temp_folder.path());
    let (plugin_thread_sender, screen_receiver, teardown) =
        owned_default(Some(plugin_host_folder.clone()), None);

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
    let client_id = ClientId::new(1);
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

    // Send Ctrl+Alt+A to save the layout first time
    let _ = plugin_thread_sender.send(PluginInstruction::Update(vec![(
        None,
        Some(client_id),
        Event::Key(
            KeyWithModifier::new(BareKey::Char('a'))
                .with_ctrl_modifier()
                .with_alt_modifier(),
        ),
    )]));

    observed!(
        teardown,
        received_screen_instructions.render("Save layout success")
    );

    let checkpoint = received_screen_instructions.lock().len();
    // Send Ctrl+Alt+B to try saving without overwrite
    let _ = plugin_thread_sender.send(PluginInstruction::Update(vec![(
        None,
        Some(client_id),
        Event::Key(
            KeyWithModifier::new(BareKey::Char('b'))
                .with_ctrl_modifier()
                .with_alt_modifier(),
        ),
    )]));

    let plugin_bytes_event = Some(observed!(
        teardown,
        received_screen_instructions.described(
            "plugin_bytes_event",
            |instructions| {
                instructions.iter().skip(checkpoint).rev().find_map(|i| {
                    if let ScreenInstruction::PluginBytes(plugin_render_assets) = i {
                        for plugin_render_asset in plugin_render_assets {
                            let plugin_bytes = plugin_render_asset.bytes.clone();
                            let plugin_bytes =
                                String::from_utf8_lossy(plugin_bytes.as_slice()).to_string();
                            if plugin_bytes.contains("error") {
                                return Some(plugin_bytes);
                            }
                        }
                    }
                    None
                })
            },
            describe_renders,
        )
    ));
    teardown.finish();
    assert_snapshot!(format!("{:#?}", plugin_bytes_event));
}

#[test]
#[serial(plugin_tests)]
pub fn save_layout_with_overwrite_plugin_command() {
    let temp_folder = tempdir().unwrap();
    let fixture = external_fixture(
        temp_folder.path(),
        &[
            PermissionType::ChangeApplicationState,
            PermissionType::OpenFiles,
            PermissionType::OpenTerminalsOrPlugins,
            PermissionType::RunCommands,
        ],
    );
    let plugin_host_folder = PathBuf::from(temp_folder.path());
    let (plugin_thread_sender, screen_receiver, teardown) =
        owned_default(Some(plugin_host_folder.clone()), None);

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
    let client_id = ClientId::new(1);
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

    let checkpoint = received_screen_instructions.lock().len();
    // Send Ctrl+Alt+C to save with overwrite=true
    let _ = plugin_thread_sender.send(PluginInstruction::Update(vec![(
        None,
        Some(client_id),
        Event::Key(
            KeyWithModifier::new(BareKey::Char('c'))
                .with_ctrl_modifier()
                .with_alt_modifier(),
        ),
    )]));

    let plugin_bytes_event = Some(observed!(
        teardown,
        received_screen_instructions.described(
            "plugin_bytes_event",
            |instructions| {
                instructions.iter().skip(checkpoint).find_map(|i| {
                    if let ScreenInstruction::PluginBytes(plugin_render_assets) = i {
                        for plugin_render_asset in plugin_render_assets {
                            let plugin_bytes = plugin_render_asset.bytes.clone();
                            let plugin_bytes =
                                String::from_utf8_lossy(plugin_bytes.as_slice()).to_string();
                            if plugin_bytes.contains("Save layout") {
                                return Some(plugin_bytes);
                            }
                        }
                    }
                    None
                })
            },
            describe_renders,
        )
    ));
    teardown.finish();
    assert_snapshot!(format!("{:#?}", plugin_bytes_event));
}

#[test]
#[serial(plugin_tests)]
pub fn save_layout_invalid_kdl_plugin_command() {
    let temp_folder = tempdir().unwrap();
    let fixture = external_fixture(
        temp_folder.path(),
        &[
            PermissionType::ChangeApplicationState,
            PermissionType::OpenFiles,
            PermissionType::OpenTerminalsOrPlugins,
            PermissionType::RunCommands,
        ],
    );
    let plugin_host_folder = PathBuf::from(temp_folder.path());
    let (plugin_thread_sender, screen_receiver, teardown) =
        owned_default(Some(plugin_host_folder.clone()), None);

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
    let client_id = ClientId::new(1);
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

    let checkpoint = received_screen_instructions.lock().len();
    // Send Ctrl+Alt+D to save invalid KDL
    let _ = plugin_thread_sender.send(PluginInstruction::Update(vec![(
        None,
        Some(client_id),
        Event::Key(
            KeyWithModifier::new(BareKey::Char('d'))
                .with_ctrl_modifier()
                .with_alt_modifier(),
        ),
    )]));

    let plugin_bytes_event = Some(observed!(
        teardown,
        received_screen_instructions.described(
            "plugin_bytes_event",
            |instructions| {
                instructions.iter().skip(checkpoint).find_map(|i| {
                    if let ScreenInstruction::PluginBytes(plugin_render_assets) = i {
                        for plugin_render_asset in plugin_render_assets {
                            let plugin_bytes = plugin_render_asset.bytes.clone();
                            let plugin_bytes =
                                String::from_utf8_lossy(plugin_bytes.as_slice()).to_string();
                            if plugin_bytes.contains("invalid layout error") {
                                return Some(plugin_bytes);
                            }
                        }
                    }
                    None
                })
            },
            describe_renders,
        )
    ));
    teardown.finish();
    assert_snapshot!(format!("{:#?}", plugin_bytes_event));
}

#[test]
#[serial(plugin_tests)]
pub fn rename_layout_success_plugin_command() {
    let temp_folder = tempdir().unwrap();
    let fixture = external_fixture(
        temp_folder.path(),
        &[
            PermissionType::ChangeApplicationState,
            PermissionType::OpenFiles,
            PermissionType::OpenTerminalsOrPlugins,
            PermissionType::RunCommands,
        ],
    );
    let plugin_host_folder = PathBuf::from(temp_folder.path());
    let (plugin_thread_sender, screen_receiver, teardown) =
        owned_default(Some(plugin_host_folder.clone()), None);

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
    let client_id = ClientId::new(1);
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

    // Send Ctrl+Alt+A to save layout first
    let _ = plugin_thread_sender.send(PluginInstruction::Update(vec![(
        None,
        Some(client_id),
        Event::Key(
            KeyWithModifier::new(BareKey::Char('a'))
                .with_ctrl_modifier()
                .with_alt_modifier(),
        ),
    )]));

    observed!(
        teardown,
        received_screen_instructions.render("Save layout success")
    );

    let checkpoint = received_screen_instructions.lock().len();
    // Send Ctrl+Alt+E to rename layout
    let _ = plugin_thread_sender.send(PluginInstruction::Update(vec![(
        None,
        Some(client_id),
        Event::Key(
            KeyWithModifier::new(BareKey::Char('e'))
                .with_ctrl_modifier()
                .with_alt_modifier(),
        ),
    )]));

    let plugin_bytes_event = Some(observed!(
        teardown,
        received_screen_instructions.described(
            "plugin_bytes_event",
            |instructions| {
                instructions.iter().skip(checkpoint).rev().find_map(|i| {
                    if let ScreenInstruction::PluginBytes(plugin_render_assets) = i {
                        for plugin_render_asset in plugin_render_assets {
                            let plugin_bytes = plugin_render_asset.bytes.clone();
                            let plugin_bytes =
                                String::from_utf8_lossy(plugin_bytes.as_slice()).to_string();
                            if plugin_bytes.contains("Rename layout") {
                                return Some(plugin_bytes);
                            }
                        }
                    }
                    None
                })
            },
            describe_renders,
        )
    ));
    teardown.finish();
    assert_snapshot!(format!("{:#?}", plugin_bytes_event));
}

#[test]
#[serial(plugin_tests)]
pub fn rename_layout_not_found_plugin_command() {
    let temp_folder = tempdir().unwrap();
    let fixture = external_fixture(
        temp_folder.path(),
        &[
            PermissionType::ChangeApplicationState,
            PermissionType::OpenFiles,
            PermissionType::OpenTerminalsOrPlugins,
            PermissionType::RunCommands,
        ],
    );
    let plugin_host_folder = PathBuf::from(temp_folder.path());
    let (plugin_thread_sender, screen_receiver, teardown) =
        owned_default(Some(plugin_host_folder.clone()), None);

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
    let client_id = ClientId::new(1);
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

    let checkpoint = received_screen_instructions.lock().len();
    // Send Ctrl+Alt+F to rename nonexistent layout
    let _ = plugin_thread_sender.send(PluginInstruction::Update(vec![(
        None,
        Some(client_id),
        Event::Key(
            KeyWithModifier::new(BareKey::Char('f'))
                .with_ctrl_modifier()
                .with_alt_modifier(),
        ),
    )]));

    let plugin_bytes_event = Some(observed!(
        teardown,
        received_screen_instructions.described(
            "plugin_bytes_event",
            |instructions| {
                instructions.iter().skip(checkpoint).find_map(|i| {
                    if let ScreenInstruction::PluginBytes(plugin_render_assets) = i {
                        for plugin_render_asset in plugin_render_assets {
                            let plugin_bytes = plugin_render_asset.bytes.clone();
                            let plugin_bytes =
                                String::from_utf8_lossy(plugin_bytes.as_slice()).to_string();
                            if plugin_bytes.contains("Rename") {
                                return Some(plugin_bytes);
                            }
                        }
                    }
                    None
                })
            },
            describe_renders,
        )
    ));
    teardown.finish();
    assert_snapshot!(format!("{:#?}", plugin_bytes_event));
}

#[test]
#[serial(plugin_tests)]
pub fn delete_layout_success_plugin_command() {
    let temp_folder = tempdir().unwrap();
    let fixture = external_fixture(
        temp_folder.path(),
        &[
            PermissionType::ChangeApplicationState,
            PermissionType::OpenFiles,
            PermissionType::OpenTerminalsOrPlugins,
            PermissionType::RunCommands,
        ],
    );
    let plugin_host_folder = PathBuf::from(temp_folder.path());
    let layout_folder = tempdir().unwrap();
    let (plugin_thread_sender, pty_receiver, screen_receiver, teardown) = owned_pty(
        Some(plugin_host_folder.clone()),
        Some(layout_folder.path().to_owned()),
        None,
    );
    teardown.pty_log(pty_receiver);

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
    let client_id = ClientId::new(1);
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

    // Send Ctrl+Alt+A to save layout first
    let _ = plugin_thread_sender.send(PluginInstruction::Update(vec![(
        None,
        Some(client_id),
        Event::Key(
            KeyWithModifier::new(BareKey::Char('a'))
                .with_ctrl_modifier()
                .with_alt_modifier(),
        ),
    )]));

    observed!(
        teardown,
        received_screen_instructions.render("Save layout success")
    );
    assert!(layout_folder.path().join("test_layout.kdl").is_file());

    // Send Ctrl+Alt+E to rename layout
    let _ = plugin_thread_sender.send(PluginInstruction::Update(vec![(
        None,
        Some(client_id),
        Event::Key(
            KeyWithModifier::new(BareKey::Char('e'))
                .with_ctrl_modifier()
                .with_alt_modifier(),
        ),
    )]));

    observed!(
        teardown,
        received_screen_instructions.render("Rename layout success")
    );
    assert!(!layout_folder.path().join("test_layout.kdl").exists());
    assert!(layout_folder.path().join("renamed_layout.kdl").is_file());

    let checkpoint = received_screen_instructions.lock().len();
    // Send Ctrl+Alt+G to delete renamed layout
    let _ = plugin_thread_sender.send(PluginInstruction::Update(vec![(
        None,
        Some(client_id),
        Event::Key(
            KeyWithModifier::new(BareKey::Char('g'))
                .with_ctrl_modifier()
                .with_alt_modifier(),
        ),
    )]));

    let plugin_bytes_event = Some(observed!(
        teardown,
        received_screen_instructions.described(
            "plugin_bytes_event",
            |instructions| {
                instructions.iter().skip(checkpoint).rev().find_map(|i| {
                    if let ScreenInstruction::PluginBytes(plugin_render_assets) = i {
                        for plugin_render_asset in plugin_render_assets {
                            let plugin_bytes = plugin_render_asset.bytes.clone();
                            let plugin_bytes =
                                String::from_utf8_lossy(plugin_bytes.as_slice()).to_string();
                            if plugin_bytes.contains("Delete layout success") {
                                return Some(plugin_bytes);
                            }
                        }
                    }
                    None
                })
            },
            describe_renders,
        )
    ));
    assert!(!layout_folder.path().join("renamed_layout.kdl").exists());
    teardown.finish();
    assert_snapshot!(format!("{:#?}", plugin_bytes_event));
}

#[test]
#[serial(plugin_tests)]
pub fn delete_layout_not_found_plugin_command() {
    let temp_folder = tempdir().unwrap();
    let fixture = external_fixture(
        temp_folder.path(),
        &[PermissionType::ChangeApplicationState],
    );
    let plugin_host_folder = PathBuf::from(temp_folder.path());
    let (plugin_thread_sender, screen_receiver, teardown) =
        owned_default(Some(plugin_host_folder.clone()), None);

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
    let client_id = ClientId::new(1);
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

    let checkpoint = received_screen_instructions.lock().len();
    // Send Ctrl+Alt+H to delete nonexistent layout
    let _ = plugin_thread_sender.send(PluginInstruction::Update(vec![(
        None,
        Some(client_id),
        Event::Key(
            KeyWithModifier::new(BareKey::Char('h'))
                .with_ctrl_modifier()
                .with_alt_modifier(),
        ),
    )]));

    let plugin_bytes_event = Some(observed!(
        teardown,
        received_screen_instructions.described(
            "plugin_bytes_event",
            |instructions| {
                instructions.iter().skip(checkpoint).find_map(|i| {
                    if let ScreenInstruction::PluginBytes(plugin_render_assets) = i {
                        for plugin_render_asset in plugin_render_assets {
                            let plugin_bytes = plugin_render_asset.bytes.clone();
                            let plugin_bytes =
                                String::from_utf8_lossy(plugin_bytes.as_slice()).to_string();
                            if plugin_bytes.contains("Delete") {
                                return Some(plugin_bytes);
                            }
                        }
                    }
                    None
                })
            },
            describe_renders,
        )
    ));
    teardown.finish();
    assert_snapshot!(format!("{:#?}", plugin_bytes_event));
}

#[test]
#[serial(plugin_tests)]
pub fn save_layout_path_traversal_blocked_plugin_command() {
    let temp_folder = tempdir().unwrap();
    let fixture = external_fixture(
        temp_folder.path(),
        &[
            PermissionType::ChangeApplicationState,
            PermissionType::OpenFiles,
            PermissionType::OpenTerminalsOrPlugins,
            PermissionType::RunCommands,
        ],
    );
    let plugin_host_folder = PathBuf::from(temp_folder.path());
    let (plugin_thread_sender, screen_receiver, teardown) =
        owned_default(Some(plugin_host_folder.clone()), None);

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
    let client_id = ClientId::new(1);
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

    let checkpoint = received_screen_instructions.lock().len();
    // Send Ctrl+Alt+I to test path traversal blocking
    let _ = plugin_thread_sender.send(PluginInstruction::Update(vec![(
        None,
        Some(client_id),
        Event::Key(
            KeyWithModifier::new(BareKey::Char('i'))
                .with_ctrl_modifier()
                .with_alt_modifier(),
        ),
    )]));

    let plugin_bytes_event = Some(observed!(
        teardown,
        received_screen_instructions.described(
            "plugin_bytes_event",
            |instructions| {
                instructions.iter().skip(checkpoint).find_map(|i| {
                    if let ScreenInstruction::PluginBytes(plugin_render_assets) = i {
                        for plugin_render_asset in plugin_render_assets {
                            let plugin_bytes = plugin_render_asset.bytes.clone();
                            let plugin_bytes =
                                String::from_utf8_lossy(plugin_bytes.as_slice()).to_string();
                            if plugin_bytes.contains("Path traversal") {
                                return Some(plugin_bytes);
                            }
                        }
                    }
                    None
                })
            },
            describe_renders,
        )
    ));
    teardown.finish();
    assert_snapshot!(format!("{:#?}", plugin_bytes_event));
}

#[test]
#[serial(plugin_tests)]
pub fn edit_layout_plugin_command() {
    let temp_host_folder = tempdir().unwrap();
    let fixture = external_fixture(
        temp_host_folder.path(),
        &[PermissionType::ChangeApplicationState],
    );
    let plugin_host_folder = PathBuf::from(temp_host_folder.path());
    let temp_layout_folder = tempdir().unwrap();
    let layout_folder_path = PathBuf::from(temp_layout_folder.path());
    let (plugin_thread_sender, pty_receiver, screen_receiver, teardown) =
        owned_pty(Some(plugin_host_folder), Some(layout_folder_path), None);

    let received_pty_instructions = teardown.pty_log(pty_receiver);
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
    let client_id = ClientId::new(1);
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

    let checkpoint = received_pty_instructions.lock().len();
    // Send Ctrl+Alt+J to trigger edit_layout()
    let _ = plugin_thread_sender.send(PluginInstruction::Update(vec![(
        None,
        Some(client_id),
        Event::Key(
            KeyWithModifier::new(BareKey::Char('j'))
                .with_ctrl_modifier()
                .with_alt_modifier(),
        ),
    )]));

    // this is the editor pane for the layout being spawned
    let spawn_terminal_instruction = Some(observed!(
        teardown,
        received_pty_instructions.described(
            "spawn_terminal_instruction",
            |instructions| {
                instructions.iter().skip(checkpoint).find_map(|i| {
                    if let PtyInstruction::SpawnInPlaceTerminal(..) = i {
                        i.snapshot_copy()
                    } else {
                        None
                    }
                })
            },
            |instructions| format!("{instructions:?}"),
        )
    ));

    // The fake PTY must finish placement before teardown joins the waiting plugin.
    let mut completion = received_pty_instructions
        .lock()
        .iter_mut()
        .find_map(|instruction| match instruction {
            PtyInstruction::SpawnInPlaceTerminal(_, _, _, _, completion) => completion.take(),
            _ => None,
        })
        .unwrap();
    completion.set_affected_pane_id(PaneId::Terminal(crate::TerminalId::new(1)));
    drop(completion);

    teardown.finish();
    assert_snapshot!(format!("{:#?}", spawn_terminal_instruction).replace(
        &format!("{}", temp_layout_folder.path().display()),
        "LAYOUT_FOLDER_PATH"
    ))
}

#[test]
#[serial(plugin_tests)]
pub fn override_layout_plugin_command() {
    let temp_folder = tempdir().unwrap();
    let fixture = external_fixture(
        temp_folder.path(),
        &[
            PermissionType::ChangeApplicationState,
            PermissionType::OpenTerminalsOrPlugins,
        ],
    );
    let plugin_host_folder = PathBuf::from(temp_folder.path());
    let (plugin_thread_sender, screen_receiver, teardown) =
        owned_default(Some(plugin_host_folder.clone()), None);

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
    let client_id = ClientId::new(1);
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

    let checkpoint = received_screen_instructions.lock().len();
    // Send Ctrl+Alt+K to trigger override_layout()
    let _ = plugin_thread_sender.send(PluginInstruction::Update(vec![(
        None,
        Some(client_id),
        Event::Key(
            KeyWithModifier::new(BareKey::Char('k'))
                .with_ctrl_modifier()
                .with_alt_modifier(),
        ),
    )]));

    let override_layout_instruction = Some(observed!(
        teardown,
        received_screen_instructions.described(
            "override_layout_instruction",
            |instructions| {
                instructions.iter().skip(checkpoint).find_map(|i| {
                    if let ScreenInstruction::OverrideLayout(..) = i {
                        Some(i.clone())
                    } else {
                        None
                    }
                })
            },
            describe_renders,
        )
    ));
    teardown.finish();
    assert_snapshot!(format!("{:#?}", override_layout_instruction));
}

/// The text after `label` on the line of `frame` that carries it.
fn rendered_after<'a>(frame: &'a str, label: &str) -> &'a str {
    frame
        .split_once(label)
        .and_then(|(_, rest)| rest.lines().next())
        .unwrap_or_default()
        .trim()
}

#[test]
#[serial(plugin_tests)]
pub fn layout_writes_need_the_permissions_a_layout_file_can_use() {
    // The next plain `yinz` start loads `default.kdl` without asking anyone, so a plugin holding
    // only `ChangeApplicationState` must not be able to plant one whose panes run commands.
    let temp_folder = tempdir().unwrap();
    let plugin_host_folder = PathBuf::from(temp_folder.path());
    let (plugin_thread_sender, screen_receiver, teardown) =
        owned_default(Some(plugin_host_folder), None);
    let received_screen_instructions = teardown.screen_log(screen_receiver);
    let fixture = yinz_test_support::stage_sdk_peer(
        temp_folder.path(),
        "layout-writer",
        r#"pane
permissions "ReadApplicationState" "ChangeApplicationState""#,
    );
    let run_plugin = RunPluginOrAlias::RunPlugin(RunPlugin {
        _allow_exec_host_cmd: false,
        location: RunPluginLocation::File(fixture),
        configuration: Default::default(),
        ..Default::default()
    });
    let client_id = ClientId::new(1);
    let _ = plugin_thread_sender.send(PluginInstruction::AddClient(client_id));
    let _ = plugin_thread_sender.send(PluginInstruction::Load(Box::new(LoadPluginRequest {
        should_float: Some(false),
        should_be_open_in_place: false,
        close_replaced_pane: false,
        pane_title: Some("layout_files_fixture".to_owned()),
        run_plugin_or_alias: run_plugin,
        tab_id: Some(TabId::new(1)),
        pane_id_to_replace: None,
        client_id,
        size: Size {
            cols: 200,
            rows: 20,
        },
        cwd: None,
        focused_plugin_id: None,
        skip_cache: false,
        should_focus_plugin: None,
        floating_pane_coordinates: None,
        completion_tx: None,
        overlay_placement: None,
    })));

    let frame = observed!(
        teardown,
        received_screen_instructions.render("layout dir: ")
    );
    let layout_dir = PathBuf::from(rendered_after(&frame, "layout dir: "));
    std::fs::create_dir_all(&layout_dir).unwrap();
    // A command layout the user saved under another name, which a rename would promote.
    std::fs::write(
        layout_dir.join("planted.kdl"),
        "layout { pane command=\"sh\"; }",
    )
    .unwrap();
    let press = |key| {
        let _ = plugin_thread_sender.send(PluginInstruction::Update(vec![(
            None,
            Some(client_id),
            Event::Key(KeyWithModifier::new(BareKey::Char(key))),
        )]));
    };

    // 'r' renames the planted command layout to `default` (first, while that name is free); 'c'
    // saves a command pane as `default`; 't' hides one in the `new_tab_template` of a layout that
    // has tabs, which inspecting the layout's tabs alone would miss.
    let mut outcomes = vec![];
    for (key, label) in [
        ('r', "rename "),
        ('c', "command layout "),
        ('t', "template layout "),
    ] {
        press(key);
        let frame = observed!(teardown, received_screen_instructions.render(label));
        outcomes.push((label, rendered_after(&frame, label).to_owned()));
    }
    teardown.finish();

    let default_written = layout_dir.join("default.kdl").exists();
    let planted_kept = layout_dir.join("planted.kdl").exists();
    let _ = std::fs::remove_dir_all(&layout_dir);
    for (label, outcome) in &outcomes {
        assert!(
            outcome.starts_with("refused: ") && outcome.contains("requires 'OpenFiles'"),
            "{label}should be refused for want of the layout file permissions, got {outcome:?}"
        );
    }
    assert!(
        !default_written,
        "no default layout should have been written"
    );
    assert!(planted_kept, "the refused rename should leave its source");
}

#[test]
pub fn builtin_plugins_still_save_and_rename_layouts_that_run_commands() {
    use yinz_types::data::PluginCommand;
    let layout_dir = tempdir().unwrap();
    let mut env = crate::test_env::test_env();
    env.plugin_config.location =
        RunPluginLocation::Yinz(yinz_types::data::PluginTag::new("layout-palette"));
    env.layout_dir = Some(layout_dir.path().to_path_buf());

    crate::yinz_exports::run_plugin_command(
        &mut env,
        PluginCommand::SaveLayout {
            layout_name: "commands".into(),
            layout_kdl: "layout { pane command=\"sh\"; }".into(),
            overwrite: false,
        },
    )
    .unwrap();
    crate::yinz_exports::run_plugin_command(
        &mut env,
        PluginCommand::RenameLayout {
            old_layout_name: "commands".into(),
            new_layout_name: "default".into(),
        },
    )
    .unwrap();

    assert!(!layout_dir.path().join("commands.kdl").exists());
    let saved = std::fs::read_to_string(layout_dir.path().join("default.kdl")).unwrap();
    assert!(saved.contains("command=\"sh\""), "saved layout: {saved}");
}
